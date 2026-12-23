import { useId, useState, type FormEvent } from 'react';
import type { AppRouter } from '@puntovivo/server';
import type { inferRouterOutputs } from '@trpc/server';
import { useTranslation } from 'react-i18next';
import { Modal } from '@/components/form-controls/Modal';
import { useToast } from '@/components/feedback/ToastProvider';
import { invalidateGroups } from '@/lib/invalidateGroups';
import { roundMoney } from '@/lib/money';
import { ChipRadioGroup } from '@/features/sales/ChipRadioGroup';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { cn, formatCurrency, formatNumber } from '@/lib/utils';

export type LotUnitCostTarget =
  inferRouterOutputs<AppRouter>['inventory']['resolveMovementSource']['lots'][number];

export interface LotUnitCostAdjustmentModalProps {
  isOpen: boolean;
  /** Live query row: the values shown and the version sent must come from the same read. */
  lot: LotUnitCostTarget;
  onClose: () => void;
}

type CostBasis = 'unit' | 'total';
const COST_BASES: readonly CostBasis[] = ['unit', 'total'];

export function LotUnitCostAdjustmentModal({
  isOpen,
  lot,
  onClose,
}: LotUnitCostAdjustmentModalProps) {
  const { t } = useTranslation(['inventory', 'errors']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const costInputId = useId();
  const reasonInputId = useId();

  const currentValue =
    lot.carryingValueCents !== null
      ? lot.carryingValueCents / 100
      : roundMoney(lot.onHand * lot.unitCost);
  const currentAmount = { unit: roundMoney(lot.unitCost), total: currentValue };

  const [basis, setBasis] = useState<CostBasis>('unit');
  const [typedAmount, setTypedAmount] = useState<string | null>(null);
  const [reason, setReason] = useState('');
  const [formError, setFormError] = useState<string | null>(null);

  const draft = typedAmount ?? String(currentAmount[basis]);
  const parsedAmount = Number(draft);
  const amount =
    draft.trim() !== '' && Number.isFinite(parsedAmount) && parsedAmount >= 0
      ? roundMoney(parsedAmount)
      : null;
  const isUnchanged = amount === currentAmount[basis];
  // The entered basis is exact and the other figure follows from it, as the server stores them.
  let projected = currentAmount;
  if (amount !== null && !isUnchanged && !lot.blockedReason) {
    projected =
      basis === 'total'
        ? { unit: roundMoney(amount / lot.onHand), total: amount }
        : { unit: amount, total: roundMoney(lot.onHand * amount) };
  }
  const valueDelta = roundMoney(projected.total - currentValue);
  const trimmedReason = reason.trim();

  const mutation = useCriticalMutation('inventoryLots.adjustUntouchedUnitCost', {
    onSuccess: async () => {
      await invalidateGroups(utils, [
        u => u.inventory.listMovements,
        u => u.inventory.listStock,
        u => u.inventory.resolveMovementSource,
        u => u.inventoryLots.list,
        u => u.inventoryLots.expiring,
      ]);
      toast.success({ title: t('inventory:movements.lotCostAdjustment.success') });
      onClose();
    },
    onError: error => {
      void utils.inventory.resolveMovementSource.invalidate();
      setFormError(
        translateServerError(error, t, t('inventory:movements.lotCostAdjustment.error'))
      );
    },
  });

  const [seenVersion, setSeenVersion] = useState(lot.valuationVersion);
  if (lot.valuationVersion !== seenVersion) {
    setSeenVersion(lot.valuationVersion);
    // A pending save refetches its own result; any other change must be announced.
    if (typedAmount !== null && !mutation.isPending) {
      setFormError(t('errors:server.STALE_VERSION'));
    }
  }
  const visibleError = lot.blockedReason
    ? t(`inventory:movements.details.lotBlocked.${lot.blockedReason}`)
    : formError;

  const handleSubmit = (event: FormEvent) => {
    event.preventDefault();
    if (lot.blockedReason) return;
    setFormError(null);
    if (amount === null) {
      setFormError(t('inventory:movements.lotCostAdjustment.costInvalid'));
      return;
    }
    if (isUnchanged) {
      setFormError(t('inventory:movements.lotCostAdjustment.unchanged'));
      return;
    }
    if (trimmedReason.length < 5) {
      setFormError(t('inventory:movements.lotCostAdjustment.reasonMin'));
      return;
    }
    mutation.mutate({
      lotId: lot.id,
      ...(basis === 'total' ? { newTotalValue: amount } : { newUnitCost: amount }),
      expectedVersion: lot.valuationVersion,
      reason: trimmedReason,
    });
  };

  return (
    <Modal
      isOpen={isOpen}
      onClose={mutation.isPending ? () => {} : onClose}
      title={t('inventory:movements.lotCostAdjustment.title', { lot: lot.lotNumber })}
      size="sm"
      footer={
        <div className="flex justify-end gap-2">
          <button
            type="button"
            className="btn-outline"
            disabled={mutation.isPending}
            onClick={onClose}
          >
            {t('inventory:movements.lotCostAdjustment.cancel')}
          </button>
          <button
            type="submit"
            form="lot-unit-cost-adjustment-form"
            className="btn-primary"
            disabled={mutation.isPending || lot.blockedReason !== null}
          >
            {mutation.isPending
              ? t('inventory:movements.lotCostAdjustment.saving')
              : t('inventory:movements.lotCostAdjustment.save')}
          </button>
        </div>
      }
    >
      <form
        id="lot-unit-cost-adjustment-form"
        onSubmit={handleSubmit}
        className="space-y-4"
        data-testid="lot-unit-cost-adjustment-form"
      >
        <dl className="grid grid-cols-3 gap-2 rounded-xl border border-line bg-surface-2/60 p-3 text-sm">
          <div>
            <dt className="text-xs text-secondary-500">
              {t('inventory:movements.details.lotOnHand')}
            </dt>
            <dd className="font-medium text-secondary-900">{formatNumber(lot.onHand)}</dd>
          </div>
          <div>
            <dt className="text-xs text-secondary-500">
              {t('inventory:movements.lotCostAdjustment.currentUnitCost')}
            </dt>
            <dd className="font-medium text-secondary-900">{formatCurrency(lot.unitCost)}</dd>
          </div>
          <div>
            <dt className="text-xs text-secondary-500">
              {t('inventory:movements.lotCostAdjustment.currentValue')}
            </dt>
            <dd className="font-medium text-secondary-900">{formatCurrency(currentValue)}</dd>
          </div>
        </dl>

        <ChipRadioGroup
          name="lot-cost-basis"
          legend={t('inventory:movements.lotCostAdjustment.basis')}
          options={COST_BASES}
          value={basis}
          onChange={next => {
            setBasis(next);
            setTypedAmount(null);
            setFormError(null);
          }}
          labelFor={option =>
            option === 'total'
              ? t('inventory:movements.lotCostAdjustment.basisTotal')
              : t('inventory:movements.details.lotUnitCost')
          }
          testIdPrefix="lot-cost-basis"
        />

        <div className="space-y-1.5">
          <label htmlFor={costInputId} className="block text-sm font-medium text-secondary-700">
            {basis === 'total'
              ? t('inventory:movements.lotCostAdjustment.projectedValue')
              : t('inventory:movements.lotCostAdjustment.newUnitCost')}
          </label>
          <input
            id={costInputId}
            type="number"
            inputMode="decimal"
            min={0}
            step="any"
            className="input w-full"
            value={draft}
            onChange={e => {
              setTypedAmount(e.target.value);
              setFormError(null);
            }}
            disabled={mutation.isPending}
            data-testid="lot-unit-cost-input"
          />
        </div>

        <dl className="grid grid-cols-2 gap-2 rounded-xl border border-line bg-surface p-3 text-sm">
          <div>
            <dt className="text-xs text-secondary-500">
              {basis === 'total'
                ? t('inventory:movements.lotCostAdjustment.newUnitCost')
                : t('inventory:movements.lotCostAdjustment.projectedValue')}
            </dt>
            <dd className="font-semibold text-secondary-900" data-testid="lot-cost-projected-value">
              {formatCurrency(basis === 'total' ? projected.unit : projected.total)}
            </dd>
          </div>
          <div>
            <dt className="text-xs text-secondary-500">
              {t('inventory:movements.lotCostAdjustment.valueDelta')}
            </dt>
            <dd
              className={cn(
                'font-semibold',
                valueDelta > 0 && 'text-success-700',
                valueDelta < 0 && 'text-danger-700',
                valueDelta === 0 && 'text-secondary-600'
              )}
              data-testid="lot-cost-delta-value"
            >
              {valueDelta > 0 ? '+' : ''}
              {formatCurrency(valueDelta)}
            </dd>
          </div>
        </dl>

        <p className="text-xs text-secondary-600">
          {t('inventory:movements.lotCostAdjustment.catalogNote')}
        </p>

        <div className="space-y-1.5">
          <div className="flex items-center justify-between">
            <label htmlFor={reasonInputId} className="block text-sm font-medium text-secondary-700">
              {t('inventory:movements.lotCostAdjustment.reason')}
            </label>
            <span className="text-xs text-secondary-500">{trimmedReason.length}/300</span>
          </div>
          <textarea
            id={reasonInputId}
            rows={3}
            maxLength={300}
            className="input w-full resize-none"
            placeholder={t('inventory:movements.lotCostAdjustment.reasonPlaceholder')}
            value={reason}
            onChange={e => {
              setReason(e.target.value);
              setFormError(null);
            }}
            disabled={mutation.isPending}
            data-testid="lot-unit-cost-reason"
          />
        </div>

        {visibleError && (
          <div
            role="alert"
            className="rounded-xl border border-danger-200 bg-danger-50 px-3 py-2 text-sm text-danger-700"
            data-testid="lot-unit-cost-error"
          >
            {visibleError}
          </div>
        )}
      </form>
    </Modal>
  );
}
