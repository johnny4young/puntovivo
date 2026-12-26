import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Scale, Tag } from 'lucide-react';
import { MIN_OPERATIONAL_QUANTITY, isFractionStepAligned } from '@puntovivo/shared/unit-math';
import { ConfirmModal, Modal } from '@/components/form-controls/Modal';
import { useToast } from '@/components/feedback/ToastProvider';
import { Button } from '@/components/ui';
import { trpc } from '@/lib/trpc';

interface BulkProduct {
  id: string;
  version: number;
  sellByFraction?: boolean;
}

type BulkFractionMode = 'enable' | 'disable';

/** Applies one change to the selected rows, one at a time, and reports what could not change. */
export function ProductBulkBar({
  selected,
  categories,
  canArchive,
  onPrintLabels,
  onDone,
}: {
  selected: readonly BulkProduct[];
  categories: ReadonlyArray<{ id: string; name: string }>;
  canArchive: boolean;
  onPrintLabels?: () => void;
  onDone: () => void;
}) {
  const { t } = useTranslation('products');
  const toast = useToast();
  const utils = trpc.useUtils();
  const updateMutation = trpc.products.update.useMutation();
  const deleteMutation = trpc.products.delete.useMutation();
  const [isWorking, setIsWorking] = useState(false);
  const [isConfirmingArchive, setIsConfirmingArchive] = useState(false);
  const [isFractionModalOpen, setIsFractionModalOpen] = useState(false);
  const [fractionMode, setFractionMode] = useState<BulkFractionMode>('enable');
  const [fractionStepInput, setFractionStepInput] = useState(String(MIN_OPERATIONAL_QUANTITY));
  const [fractionMinimumInput, setFractionMinimumInput] = useState(
    String(MIN_OPERATIONAL_QUANTITY)
  );

  const applyToEach = async (
    targets: readonly BulkProduct[],
    change: (product: BulkProduct) => Promise<unknown>,
    skipped = 0
  ) => {
    setIsWorking(true);
    let failed = 0;
    for (const product of targets) {
      try {
        await change(product);
      } catch {
        failed += 1;
      }
    }
    await Promise.all([
      utils.products.list.invalidate(),
      utils.products.getById.invalidate(),
      utils.products.semanticSearch?.invalidate?.(),
      utils.setupReadiness.get.invalidate(),
    ]);
    setIsWorking(false);
    const done = targets.length - failed;
    if (failed > 0) {
      toast.warning({ title: t('bulk.partial', { done, failed }) });
    } else if (skipped > 0) {
      toast.success({ title: t('bulk.doneWithSkipped', { count: done, skipped }) });
    } else {
      toast.success({ title: t('bulk.done', { count: done }) });
    }
    onDone();
  };

  const openFractionModal = () => {
    setFractionMode('enable');
    setFractionStepInput(String(MIN_OPERATIONAL_QUANTITY));
    setFractionMinimumInput(String(MIN_OPERATIONAL_QUANTITY));
    setIsFractionModalOpen(true);
  };

  const eligibleForEnable = selected.filter(product => !product.sellByFraction);
  const skippedForEnable = selected.length - eligibleForEnable.length;
  const parsedStep = Number(fractionStepInput.replace(',', '.'));
  const parsedMinimum = Number(fractionMinimumInput.replace(',', '.'));

  let fractionValidationError: string | null = null;
  if (fractionMode === 'enable') {
    if (!Number.isFinite(parsedStep) || parsedStep < MIN_OPERATIONAL_QUANTITY) {
      fractionValidationError = t('bulk.fraction.errorStep', { min: MIN_OPERATIONAL_QUANTITY });
    } else if (!Number.isFinite(parsedMinimum) || parsedMinimum < parsedStep) {
      fractionValidationError = t('bulk.fraction.errorMinimumBelowStep');
    } else if (!isFractionStepAligned(parsedMinimum, parsedStep)) {
      fractionValidationError = t('bulk.fraction.errorMinimumNotAligned');
    }
  }

  const canConfirmFraction =
    !isWorking &&
    (fractionMode === 'disable'
      ? selected.length > 0
      : eligibleForEnable.length > 0 && fractionValidationError === null);

  const handleConfirmFraction = async () => {
    if (!canConfirmFraction) return;
    if (fractionMode === 'enable') {
      setIsFractionModalOpen(false);
      await applyToEach(
        eligibleForEnable,
        product =>
          updateMutation.mutateAsync({
            id: product.id,
            version: product.version,
            sellByFraction: true,
            fractionStep: parsedStep,
            fractionMinimum: parsedMinimum,
          }),
        skippedForEnable
      );
      return;
    }
    setIsFractionModalOpen(false);
    await applyToEach(selected, product =>
      updateMutation.mutateAsync({
        id: product.id,
        version: product.version,
        sellByFraction: false,
        fractionStep: null,
        fractionMinimum: null,
      })
    );
  };

  return (
    <div
      className="flex flex-wrap items-center gap-2 rounded-xl border border-primary-200 bg-primary-50 px-3 py-2 text-sm text-primary-900"
      role="group"
      aria-label={t('bulk.label')}
      data-testid="products-bulk-bar"
    >
      <span className="font-semibold" data-testid="products-bulk-count">
        {t('bulk.selected', { count: selected.length })}
      </span>
      <select
        className="input min-h-11 w-auto"
        aria-label={t('bulk.moveCategory')}
        disabled={isWorking}
        value=""
        onChange={event => {
          const categoryId = event.target.value;
          if (!categoryId) return;
          void applyToEach(selected, product =>
            updateMutation.mutateAsync({ id: product.id, version: product.version, categoryId })
          );
        }}
        data-testid="products-bulk-category"
      >
        <option value="">{t('bulk.moveCategory')}</option>
        {categories.map(category => (
          <option key={category.id} value={category.id}>
            {category.name}
          </option>
        ))}
      </select>
      <button
        type="button"
        className="btn-outline inline-flex min-h-11 items-center gap-1.5"
        disabled={isWorking}
        onClick={openFractionModal}
        data-testid="products-bulk-fraction"
      >
        <Scale className="h-4 w-4" aria-hidden="true" />
        {t('bulk.fraction.button')}
      </button>
      {onPrintLabels && (
        <button
          type="button"
          className="btn-outline inline-flex min-h-11 items-center gap-1.5"
          disabled={isWorking}
          onClick={onPrintLabels}
          data-testid="products-bulk-labels"
        >
          <Tag className="h-4 w-4" aria-hidden="true" />
          {t('bulk.printLabels')}
        </button>
      )}
      {canArchive && (
        <button
          type="button"
          className="btn-outline min-h-11"
          disabled={isWorking}
          onClick={() => setIsConfirmingArchive(true)}
          data-testid="products-bulk-archive"
        >
          {t('bulk.archive')}
        </button>
      )}
      <button
        type="button"
        className="btn-ghost min-h-11"
        disabled={isWorking}
        onClick={onDone}
        data-testid="products-bulk-clear"
      >
        {t('bulk.clear')}
      </button>
      <Modal
        isOpen={isFractionModalOpen}
        onClose={() => {
          if (!isWorking) setIsFractionModalOpen(false);
        }}
        title={t('bulk.fraction.modalTitle', { count: selected.length })}
        size="sm"
        closeOnBackdrop={!isWorking}
        closeOnEsc={!isWorking}
        showCloseButton={!isWorking}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button
              type="button"
              variant="outline"
              disabled={isWorking}
              onClick={() => setIsFractionModalOpen(false)}
            >
              {t('common:actions.cancel')}
            </Button>
            <Button
              type="button"
              variant="primary"
              disabled={!canConfirmFraction}
              onClick={() => void handleConfirmFraction()}
              data-testid="products-bulk-fraction-confirm"
            >
              {t('bulk.fraction.confirm')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <div
            className="grid grid-cols-2 gap-2"
            role="radiogroup"
            aria-label={t('bulk.fraction.modeLabel')}
          >
            <button
              type="button"
              role="radio"
              aria-checked={fractionMode === 'enable'}
              disabled={isWorking}
              onClick={() => setFractionMode('enable')}
              data-testid="products-bulk-fraction-mode-enable"
              className={`rounded-xl border px-3 py-2 text-sm font-medium transition-colors ${
                fractionMode === 'enable'
                  ? 'border-primary-500 bg-primary-50 text-primary-900'
                  : 'border-line bg-surface text-secondary-700 hover:bg-surface-2'
              }`}
            >
              {t('bulk.fraction.modeEnable')}
            </button>
            <button
              type="button"
              role="radio"
              aria-checked={fractionMode === 'disable'}
              disabled={isWorking}
              onClick={() => setFractionMode('disable')}
              data-testid="products-bulk-fraction-mode-disable"
              className={`rounded-xl border px-3 py-2 text-sm font-medium transition-colors ${
                fractionMode === 'disable'
                  ? 'border-primary-500 bg-primary-50 text-primary-900'
                  : 'border-line bg-surface text-secondary-700 hover:bg-surface-2'
              }`}
            >
              {t('bulk.fraction.modeDisable')}
            </button>
          </div>

          {fractionMode === 'enable' ? (
            <div className="space-y-3">
              <div className="grid gap-3 sm:grid-cols-2">
                <div>
                  <label htmlFor="bulk-fraction-step" className="label mb-1.5 block">
                    {t('form.fields.fractionStep')}
                  </label>
                  <input
                    id="bulk-fraction-step"
                    type="number"
                    min={MIN_OPERATIONAL_QUANTITY}
                    step="any"
                    disabled={isWorking}
                    value={fractionStepInput}
                    onChange={event => setFractionStepInput(event.target.value)}
                    className="pv-input w-full"
                    data-testid="products-bulk-fraction-step"
                  />
                </div>
                <div>
                  <label htmlFor="bulk-fraction-minimum" className="label mb-1.5 block">
                    {t('form.fields.fractionMinimum')}
                  </label>
                  <input
                    id="bulk-fraction-minimum"
                    type="number"
                    min={MIN_OPERATIONAL_QUANTITY}
                    step="any"
                    disabled={isWorking}
                    value={fractionMinimumInput}
                    onChange={event => setFractionMinimumInput(event.target.value)}
                    className="pv-input w-full"
                    data-testid="products-bulk-fraction-minimum"
                  />
                </div>
              </div>
              {fractionValidationError ? (
                <p className="text-xs text-danger-700" role="alert">
                  {fractionValidationError}
                </p>
              ) : null}
              {skippedForEnable > 0 ? (
                <p className="rounded-lg border border-warning-200 bg-warning-50 px-3 py-2 text-xs text-warning-800">
                  {eligibleForEnable.length === 0
                    ? t('bulk.fraction.allAlreadyFractional')
                    : t('bulk.fraction.skippedExisting', { count: skippedForEnable })}
                </p>
              ) : null}
            </div>
          ) : (
            <p className="text-sm text-secondary-700">{t('bulk.fraction.disableMessage')}</p>
          )}
        </div>
      </Modal>
      <ConfirmModal
        isOpen={isConfirmingArchive}
        onClose={() => setIsConfirmingArchive(false)}
        onConfirm={() => {
          setIsConfirmingArchive(false);
          void applyToEach(selected, product => deleteMutation.mutateAsync({ id: product.id }));
        }}
        title={t('bulk.archiveTitle', { count: selected.length })}
        message={t('bulk.archiveMessage')}
      />
    </div>
  );
}
