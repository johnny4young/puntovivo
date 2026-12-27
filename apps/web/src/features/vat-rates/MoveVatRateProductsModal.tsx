import { useId, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { useToast } from '@/components/feedback/ToastProvider';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { useDebouncedValue } from '@/hooks/useDebouncedValue';
import { CATALOG_METADATA_INVALIDATIONS, invalidateGroups } from '@/lib/invalidateGroups';
import { onErrorToast } from '@/lib/mutationHelpers';
import { trpc } from '@/lib/trpc';
import type { VatRate } from '@/types';
import { VatRateImpactTable } from './VatRateImpactTable';

interface MoveVatRateProductsModalProps {
  from: VatRate;
  vatRates: readonly VatRate[];
  onClose: () => void;
}

/** Moves the products the administrator picks from one rate to another in one step. */
export function MoveVatRateProductsModal({
  from,
  vatRates,
  onClose,
}: MoveVatRateProductsModalProps) {
  const { t } = useTranslation('vatRates');
  const toast = useToast();
  const utils = trpc.useUtils();
  const fieldId = useId();
  const [targetId, setTargetId] = useState('');
  const [search, setSearch] = useState('');
  const [selectedIds, setSelectedIds] = useState<ReadonlySet<string>>(new Set());
  const debouncedSearch = useDebouncedValue(search.trim(), 200);

  const usageQuery = trpc.vatRates.productUsage.useQuery({
    id: from.id,
    ...(debouncedSearch ? { search: debouncedSearch } : {}),
  });
  const moveMutation = trpc.vatRates.moveProducts.useMutation({
    onSuccess: async result => {
      await invalidateGroups(utils, [
        ...CATALOG_METADATA_INVALIDATIONS,
        u => u.vatRates.productUsage,
      ]);
      toast.success({ title: t('move.done', { count: result.productsUpdated }) });
      onClose();
    },
    onError: onErrorToast(toast, t, { titleKey: 'vatRates:move.error' }),
  });

  const targets = vatRates.filter(rate => rate.id !== from.id && rate.isActive);
  const target = targets.find(rate => rate.id === targetId) ?? null;
  const items = usageQuery.data?.items ?? [];
  const matching = usageQuery.data?.matching ?? 0;
  // A selection never reaches products the current search hides.
  const selected = items.filter(product => selectedIds.has(product.id));
  const isMoving = moveMutation.isPending;

  const toggle = (id: string) =>
    setSelectedIds(current => {
      const next = new Set(current);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  const toggleAll = () =>
    setSelectedIds(selected.length === items.length ? new Set() : new Set(items.map(p => p.id)));

  return (
    <Modal
      isOpen
      onClose={() => {
        if (!isMoving) onClose();
      }}
      title={t('move.title', { name: from.name })}
      size="full"
      closeOnBackdrop={!isMoving}
      closeOnEsc={!isMoving}
      footer={
        <>
          <ModalButton onClick={onClose} disabled={isMoving}>
            {t('common:actions.cancel')}
          </ModalButton>
          <ModalButton
            variant="primary"
            disabled={isMoving || !target || selected.length === 0}
            onClick={() => {
              if (!target) return;
              moveMutation.mutate({
                fromVatRateId: from.id,
                toVatRateId: target.id,
                productIds: selected.map(product => product.id),
              });
            }}
          >
            {isMoving ? t('form.submitting') : t('move.submit', { count: selected.length })}
          </ModalButton>
        </>
      }
    >
      <div className="space-y-4" data-testid="vat-rate-move-products">
        <div className="grid gap-4 md:grid-cols-2">
          <div>
            <label htmlFor={`${fieldId}-target`} className="label">
              {t('move.target')}
            </label>
            <select
              id={`${fieldId}-target`}
              className="input mt-1"
              value={targetId}
              disabled={isMoving}
              onChange={event => setTargetId(event.target.value)}
            >
              <option value="">{t('move.targetPlaceholder')}</option>
              {targets.map(rate => (
                <option key={rate.id} value={rate.id}>
                  {t('move.targetOption', { name: rate.name, rate: rate.rate })}
                </option>
              ))}
            </select>
          </div>
          <div>
            <label htmlFor={`${fieldId}-search`} className="label">
              {t('move.search')}
            </label>
            <input
              id={`${fieldId}-search`}
              type="search"
              className="input mt-1"
              maxLength={100}
              value={search}
              disabled={isMoving}
              onChange={event => setSearch(event.target.value)}
            />
          </div>
        </div>

        {usageQuery.isLoading ? (
          <p role="status" className="text-sm text-secondary-600">
            {t('move.loading')}
          </p>
        ) : usageQuery.error ? (
          <div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-danger-500">
            <p>{t('move.loadError')}</p>
            <button
              type="button"
              className="btn-outline"
              onClick={() => {
                void usageQuery.refetch();
              }}
            >
              {t('common:actions.retry')}
            </button>
          </div>
        ) : items.length === 0 ? (
          <p className="text-sm text-secondary-600">
            {debouncedSearch ? t('move.noMatches') : t('move.empty')}
          </p>
        ) : (
          <>
            <VatRateImpactTable
              products={items}
              nextRate={target?.rate ?? null}
              selection={{
                selectedIds,
                onToggle: toggle,
                onToggleAll: toggleAll,
                disabled: isMoving,
              }}
            />
            {matching > items.length ? (
              <p className="text-xs text-secondary-600">
                {t('move.limited', { shown: items.length, total: matching })}
              </p>
            ) : null}
            <p className="text-xs leading-5 text-secondary-600">{t('impact.timing')}</p>
          </>
        )}
      </div>
    </Modal>
  );
}
