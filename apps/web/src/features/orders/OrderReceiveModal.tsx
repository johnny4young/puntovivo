import { useState } from 'react';
import { useForm } from 'react-hook-form';
import { useTranslation } from 'react-i18next';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { formatCurrency } from '@/lib/utils';
import type { Order } from '@/types';
import {
  getSerializedQuantity,
  hasDuplicateSerialNumbers,
  parseSerialNumbers,
} from '@/features/inventory/serialNumbers';
import { LotReceiptEditor } from '@/features/inventory/LotEditors';
import {
  createLotReceiptDraft,
  normalizeLotReceipts,
  sumLotReceiptQuantity,
  type LotReceiptDraft,
  type LotReceiptPayload,
} from '@/features/inventory/lotForm';
import { useSingleFlightSubmit } from '@/lib/useSingleFlightSubmit';

interface OrderReceiveFormValues {
  items: Array<{
    orderItemId: string;
    quantity: number;
    serialNumbers: string;
  }>;
  notes: string;
}

export interface OrderReceiveValues {
  items: Array<{
    orderItemId: string;
    quantity: number;
    serialNumbers?: string[];
    lotReceipts?: LotReceiptPayload[];
  }>;
  notes: string;
}

interface OrderReceiveModalProps {
  isOpen: boolean;
  order: Order;
  isSaving: boolean;
  error: string | null;
  onClose: () => void;
  onSubmit: (values: OrderReceiveValues) => Promise<void>;
}

export function OrderReceiveModal({
  isOpen,
  order,
  isSaving,
  error,
  onClose,
  onSubmit,
}: OrderReceiveModalProps) {
  const { t } = useTranslation('inventory');
  const form = useForm<OrderReceiveFormValues>({
    defaultValues: {
      items: (order.items ?? []).map(item => ({
        orderItemId: item.id,
        quantity: 0,
        serialNumbers: '',
      })),
      notes: '',
    },
  });
  const [lotDraftsByItemId, setLotDraftsByItemId] = useState<Record<string, LotReceiptDraft[]>>(
    () =>
      Object.fromEntries(
        (order.items ?? [])
          .filter(item => item.tracksLots)
          .map(item => [item.id, [createLotReceiptDraft()]])
      )
  );

  // Mirrors the confirm button's disabled expression, so the Enter path
  // cannot submit what the click path refuses.
  const canSubmit = !isSaving;
  const handleSubmit = form.handleSubmit(
    useSingleFlightSubmit(canSubmit, async values => {
      const selectedItems = values.items.filter((item, index) => {
        const orderItem = order.items?.[index];
        if (orderItem?.tracksSerials) return parseSerialNumbers(item.serialNumbers).length > 0;
        if (orderItem?.tracksLots) {
          return sumLotReceiptQuantity(lotDraftsByItemId[item.orderItemId] ?? []) > 0;
        }
        return Number(item.quantity) > 0;
      });

      if (selectedItems.length === 0) {
        form.setError('root', {
          type: 'manual',
          message: t('orders.minItems'),
        });
        return;
      }

      const normalizedItems: OrderReceiveValues['items'] = [];
      for (const item of selectedItems) {
        const serialNumbers = parseSerialNumbers(item.serialNumbers);
        const orderItem = order.items?.find(candidate => candidate.id === item.orderItemId);
        const lotDrafts = lotDraftsByItemId[item.orderItemId] ?? [];
        const lotReceipts = orderItem?.tracksLots ? normalizeLotReceipts(lotDrafts) : null;
        const lotBaseQuantity = sumLotReceiptQuantity(lotDrafts);
        const maximumBaseQuantity =
          (orderItem?.remainingQuantity ?? orderItem?.quantity ?? 0) *
          (orderItem?.unitEquivalence ?? 1);
        if (
          orderItem?.tracksLots &&
          (!lotReceipts || lotBaseQuantity <= 0 || lotBaseQuantity - maximumBaseQuantity > 1e-6)
        ) {
          form.setError('root', {
            type: 'manual',
            message: t('lots.receipt.invalidPartial'),
          });
          return;
        }
        normalizedItems.push({
          orderItemId: item.orderItemId,
          quantity:
            serialNumbers.length > 0
              ? getSerializedQuantity(serialNumbers.length, orderItem?.unitEquivalence ?? 1)
              : orderItem?.tracksLots
                ? lotBaseQuantity / (orderItem.unitEquivalence || 1)
                : Number(item.quantity),
          ...(serialNumbers.length > 0 ? { serialNumbers } : {}),
          ...(lotReceipts ? { lotReceipts } : {}),
        });
      }

      await onSubmit({ items: normalizedItems, notes: values.notes });
    }),
    () => undefined
  );

  return (
    <Modal
      isOpen={isOpen}
      onClose={onClose}
      title={t('orders.modalTitle', { number: order.orderNumber })}
      size="xl"
      footer={
        <>
          <ModalButton onClick={onClose} disabled={isSaving}>
            {t('orders.cancel')}
          </ModalButton>
          <ModalButton variant="primary" onClick={handleSubmit} disabled={isSaving}>
            {isSaving ? t('orders.submitting') : t('orders.save')}
          </ModalButton>
        </>
      }
    >
      <form className="space-y-4" onSubmit={handleSubmit}>
        <div className="rounded-xl border border-primary-200 bg-primary-50 px-4 py-4">
          <p className="text-sm text-primary-700">{t('orders.hint')}</p>
        </div>

        <div className="space-y-3">
          {(order.items ?? []).map((item, index) => {
            const receivedQuantity = item.receivedQuantity ?? 0;
            const remainingQuantity = item.remainingQuantity ?? item.quantity;
            const remainingSerialCount = Math.round(remainingQuantity * item.unitEquivalence);
            const fieldError = form.formState.errors.items?.[index]?.quantity?.message;
            const serialFieldError = form.formState.errors.items?.[index]?.serialNumbers?.message;
            const lotDrafts = lotDraftsByItemId[item.id] ?? [];
            const receivedLotBaseQuantity = sumLotReceiptQuantity(lotDrafts);

            return (
              <div key={item.id} className="rounded-xl border border-secondary-200 px-4 py-4">
                <div className="flex flex-col gap-4 lg:flex-row lg:items-center lg:justify-between">
                  <div>
                    <p className="text-sm font-medium text-secondary-900">
                      {item.productName ?? item.productId}
                    </p>
                    <p className="text-xs text-secondary-500">
                      {item.productSku ?? t('orders.noSku')}
                      {' · '}
                      {item.unitName ?? item.unitAbbreviation ?? item.unitId}
                    </p>
                    <p className="mt-2 text-sm text-secondary-600">
                      {t('orders.costEach', { amount: formatCurrency(item.costPerUnit) })}
                    </p>
                  </div>

                  <div className="grid gap-3 sm:grid-cols-3">
                    <div className="rounded-lg bg-secondary-50 px-3 py-2 text-sm">
                      <p className="text-secondary-500">{t('orders.ordered')}</p>
                      <p className="font-medium text-secondary-900">{item.quantity}</p>
                    </div>
                    <div className="rounded-lg bg-secondary-50 px-3 py-2 text-sm">
                      <p className="text-secondary-500">{t('orders.received')}</p>
                      <p className="font-medium text-secondary-900">{receivedQuantity}</p>
                    </div>
                    <div className="rounded-lg bg-secondary-50 px-3 py-2 text-sm">
                      <p className="text-secondary-500">{t('orders.pending')}</p>
                      <p className="font-medium text-secondary-900">{remainingQuantity}</p>
                    </div>
                  </div>
                </div>

                {item.tracksSerials && (
                  <div className="mt-4">
                    <label htmlFor={`order-receive-serials-${item.id}`} className="label">
                      {t('orders.serialNumbers')}
                    </label>
                    <textarea
                      id={`order-receive-serials-${item.id}`}
                      className="input mt-1 min-h-24 font-mono text-xs"
                      placeholder={t('orders.serialNumbersPlaceholder')}
                      {...form.register(`items.${index}.serialNumbers`, {
                        validate: value => {
                          const count = parseSerialNumbers(value).length;
                          if (hasDuplicateSerialNumbers(value)) {
                            return t('orders.serialNumbersDuplicate');
                          }
                          return (
                            count <= remainingSerialCount ||
                            t('orders.receiveQtyMax', { count: remainingSerialCount })
                          );
                        },
                        onChange: event => {
                          form.setValue(
                            `items.${index}.quantity`,
                            getSerializedQuantity(
                              parseSerialNumbers(event.target.value).length,
                              item.unitEquivalence
                            ),
                            { shouldValidate: true }
                          );
                        },
                      })}
                    />
                    {serialFieldError && (
                      <p className="mt-1 text-sm text-danger-500">{serialFieldError}</p>
                    )}
                  </div>
                )}

                {item.tracksLots && (
                  <LotReceiptEditor
                    idPrefix={`order-${item.id}`}
                    value={lotDrafts}
                    maximumBaseQuantity={remainingQuantity * item.unitEquivalence}
                    disabled={isSaving || remainingQuantity <= 0}
                    onChange={next =>
                      setLotDraftsByItemId(current => ({ ...current, [item.id]: next }))
                    }
                  />
                )}

                <div className="mt-4 max-w-[180px]">
                  <label htmlFor={`order-receive-${item.id}`} className="label">
                    {t('orders.receiveQty')}
                  </label>
                  {item.tracksLots ? (
                    <input
                      id={`order-receive-${item.id}`}
                      type="number"
                      className="input mt-1"
                      value={receivedLotBaseQuantity / item.unitEquivalence}
                      readOnly
                      aria-readonly="true"
                    />
                  ) : (
                    <input
                      id={`order-receive-${item.id}`}
                      type="number"
                      min={0}
                      max={remainingQuantity}
                      step="any"
                      className="input mt-1"
                      disabled={remainingQuantity <= 0}
                      readOnly={item.tracksSerials}
                      aria-readonly={item.tracksSerials}
                      {...form.register(`items.${index}.quantity`, {
                        valueAsNumber: true,
                        min: {
                          value: 0,
                          message: t('orders.receiveQtyMin'),
                        },
                        validate: value =>
                          value <= remainingQuantity ||
                          t('orders.receiveQtyMax', { count: remainingQuantity }),
                      })}
                    />
                  )}
                  {fieldError && <p className="mt-1 text-sm text-danger-500">{fieldError}</p>}
                </div>
              </div>
            );
          })}
        </div>

        <div>
          <label htmlFor="order-receive-notes" className="label">
            {t('orders.receiptNotes')}
          </label>
          <textarea
            id="order-receive-notes"
            maxLength={2000}
            className="input mt-1 min-h-[96px]"
            placeholder={t('orders.receiptNotesPlaceholder')}
            {...form.register('notes')}
          />
        </div>

        {(form.formState.errors.root?.message || error) && (
          <p className="text-sm text-danger-500">{form.formState.errors.root?.message ?? error}</p>
        )}
      </form>
    </Modal>
  );
}
