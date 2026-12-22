import { useId, useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { Modal } from '@/components/form-controls/Modal';
import { useToast } from '@/components/feedback/ToastProvider';
import { invalidateGroups } from '@/lib/invalidateGroups';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { cn, formatCurrency, formatNumber } from '@/lib/utils';

export interface LotUnitCostTarget {
  id: string;
  lotNumber: string;
  onHand: number;
  unitCost: number;
  carryingValueCents: number | null;
}

export interface LotUnitCostAdjustmentModalProps {
  isOpen: boolean;
  lot: LotUnitCostTarget;
  onClose: () => void;
  onAdjusted?: (() => void) | undefined;
}

function roundMoneyClient(value: number): number {
  return Math.round((value + Number.EPSILON) * 100) / 100;
}

export function LotUnitCostAdjustmentModal({
  isOpen,
  lot,
  onClose,
  onAdjusted,
}: LotUnitCostAdjustmentModalProps) {
  const { t } = useTranslation(['inventory', 'errors']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const costInputId = useId();
  const reasonInputId = useId();

  const [costDraft, setCostDraft] = useState(() => String(lot.unitCost));
  const [reason, setReason] = useState('');
  const [formError, setFormError] = useState<string | null>(null);

  const currentValue =
    lot.carryingValueCents !== null
      ? lot.carryingValueCents / 100
      : roundMoneyClient(lot.onHand * lot.unitCost);

  const parsedCost = Number(costDraft);
  const hasValidCost = costDraft.trim() !== '' && Number.isFinite(parsedCost) && parsedCost >= 0;
  const roundedCost = hasValidCost ? roundMoneyClient(parsedCost) : null;
  const projectedValue =
    roundedCost !== null ? roundMoneyClient(lot.onHand * roundedCost) : currentValue;
  const valueDelta = roundMoneyClient(projectedValue - currentValue);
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
      onAdjusted?.();
      onClose();
    },
    onError: error => {
      setFormError(
        translateServerError(error, t, t('inventory:movements.lotCostAdjustment.error'))
      );
    },
  });

  const handleSubmit = (event: FormEvent) => {
    event.preventDefault();
    setFormError(null);
    if (!hasValidCost || roundedCost === null) {
      setFormError(t('inventory:movements.lotCostAdjustment.costInvalid'));
      return;
    }
    if (
      roundedCost === roundMoneyClient(lot.unitCost) &&
      Math.round(projectedValue * 100) === Math.round(currentValue * 100)
    ) {
      setFormError(t('inventory:movements.lotCostAdjustment.unchanged'));
      return;
    }
    if (trimmedReason.length < 5) {
      setFormError(t('inventory:movements.lotCostAdjustment.reasonMin'));
      return;
    }
    mutation.mutate({
      lotId: lot.id,
      newUnitCost: roundedCost,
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
            disabled={mutation.isPending}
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
              {t('inventory:movements.lotCostAdjustment.onHand')}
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

        <div className="space-y-1.5">
          <label htmlFor={costInputId} className="block text-sm font-medium text-secondary-700">
            {t('inventory:movements.lotCostAdjustment.newUnitCost')}
          </label>
          <input
            id={costInputId}
            type="number"
            inputMode="decimal"
            min={0}
            step="any"
            className="input w-full"
            value={costDraft}
            onChange={e => {
              setCostDraft(e.target.value);
              setFormError(null);
            }}
            disabled={mutation.isPending}
            data-testid="lot-unit-cost-input"
          />
        </div>

        <dl className="grid grid-cols-2 gap-2 rounded-xl border border-line bg-surface p-3 text-sm">
          <div>
            <dt className="text-xs text-secondary-500">
              {t('inventory:movements.lotCostAdjustment.projectedValue')}
            </dt>
            <dd className="font-semibold text-secondary-900" data-testid="lot-cost-projected-value">
              {formatCurrency(projectedValue)}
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

        {formError && (
          <div
            role="alert"
            className="rounded-xl border border-danger-200 bg-danger-50 px-3 py-2 text-sm text-danger-700"
            data-testid="lot-unit-cost-error"
          >
            {formError}
          </div>
        )}
      </form>
    </Modal>
  );
}
