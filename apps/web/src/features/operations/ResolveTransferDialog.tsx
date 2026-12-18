import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle } from 'lucide-react';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { StatusStrip } from '@/components/ui';
import { useToast } from '@/components/feedback/ToastProvider';
import { translateServerError } from '@/lib/translateServerError';
import { trpc } from '@/lib/trpc';
import { formatCurrency, formatDateTime } from '@/lib/utils';
import type { TransferReconciliationRow } from './transferReconciliationPresentation';

type TransferResolution =
  'surplus_refunded' | 'surplus_kept' | 'accept_shortfall' | 'void_deposit' | 'reject';

export interface ResolveTransferDialogProps {
  row: TransferReconciliationRow | null;
  onClose: () => void;
}

function makeAttemptKey(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  return `trf-res-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

function availableResolutions(row: TransferReconciliationRow): TransferResolution[] {
  const options: TransferResolution[] = [];
  if (row.surplusAmount > 0) {
    options.push('surplus_refunded', 'surplus_kept');
  }
  if (row.amount - row.appliedAmount > 0) {
    options.push('accept_shortfall');
  }
  if ((row.deposits?.length ?? 0) > 0) {
    options.push('void_deposit');
  }
  options.push('reject');
  return options;
}

export function ResolveTransferDialog({
  row,
  onClose,
}: ResolveTransferDialogProps): React.ReactElement | null {
  const { t } = useTranslation(['operations', 'errors']);
  const toast = useToast();
  const utils = trpc.useUtils();

  const options = useMemo(() => (row ? availableResolutions(row) : []), [row]);
  const deposits = useMemo(() => row?.deposits ?? [], [row]);

  const [resolution, setResolution] = useState<TransferResolution>(() =>
    row ? (availableResolutions(row)[0] ?? 'reject') : 'reject'
  );
  const [voidDepositKey, setVoidDepositKey] = useState(() => {
    const first = row?.deposits?.[0];
    return first ? (first.idempotencyKey ?? first.auditLogId) : '';
  });
  const [note, setNote] = useState('');
  const [attemptKey] = useState(() => makeAttemptKey());
  const [validationError, setValidationError] = useState<string | null>(null);
  const [serverError, setServerError] = useState<string | null>(null);

  const resolveMutation = trpc.payments.resolveTransferReconciliation.useMutation({
    onSuccess: async () => {
      await Promise.all([
        utils.payments.transferReconciliation.invalidate(),
        utils.payments.pendingTransfers.invalidate(),
      ]);
      toast.success({ title: t('operations:payments.transfers.resolveDialog.success') });
      onClose();
    },
    onError: err => {
      setServerError(
        translateServerError(err, t, t('operations:payments.transfers.resolveDialog.error'))
      );
    },
  });

  if (!row) return null;

  const shortfall = Math.max(0, row.amount - row.appliedAmount);
  const isSubmitting = resolveMutation.isPending;

  const handleSubmit = (event?: React.FormEvent) => {
    event?.preventDefault();
    if (isSubmitting || !row.siteId) return;
    const trimmedNote = note.trim();
    if (trimmedNote.length < 3) {
      setValidationError(t('operations:payments.transfers.resolveDialog.noteRequired'));
      return;
    }
    if (resolution === 'void_deposit' && !voidDepositKey) {
      setValidationError(t('operations:payments.transfers.resolveDialog.error'));
      return;
    }
    setValidationError(null);
    setServerError(null);
    resolveMutation.mutate({
      siteId: row.siteId,
      saleId: row.saleId,
      salePaymentId: row.salePaymentId,
      resolution,
      note: trimmedNote,
      idempotencyKey: attemptKey,
      ...(resolution === 'void_deposit' ? { voidDepositKey } : {}),
    });
  };

  return (
    <Modal
      isOpen={row !== null}
      onClose={isSubmitting ? () => {} : onClose}
      size="lg"
      title={t('operations:payments.transfers.resolveDialog.title')}
      footer={
        <>
          <ModalButton onClick={onClose} disabled={isSubmitting}>
            {t('operations:payments.transfers.resolveDialog.cancel')}
          </ModalButton>
          <ModalButton
            variant="primary"
            onClick={() => handleSubmit()}
            disabled={!row.siteId}
            pending={isSubmitting}
            testId="transfer-resolve-submit"
          >
            {isSubmitting
              ? t('operations:payments.transfers.resolveDialog.saving')
              : t('operations:payments.transfers.resolveDialog.confirm')}
          </ModalButton>
        </>
      }
    >
      <form className="space-y-5" onSubmit={handleSubmit} noValidate>
        <section className="surface-panel-muted p-4" data-testid="transfer-resolve-summary">
          <p className="sales-cap">
            {t('operations:payments.transfers.resolveDialog.summaryHeading')}
          </p>
          <dl className="mt-2 grid grid-cols-2 gap-x-4 gap-y-2 text-sm md:grid-cols-4">
            <div>
              <dt className="text-secondary-500">
                {t('operations:payments.transfers.resolveDialog.sale')}
              </dt>
              <dd className="font-medium">{row.saleNumber ?? row.saleId}</dd>
            </div>
            <div>
              <dt className="text-secondary-500">
                {t('operations:payments.transfers.resolveDialog.expected')}
              </dt>
              <dd className="font-mono font-medium">{formatCurrency(row.amount)}</dd>
            </div>
            <div>
              <dt className="text-secondary-500">
                {t('operations:payments.transfers.resolveDialog.applied')}
              </dt>
              <dd className="font-mono font-medium">{formatCurrency(row.appliedAmount)}</dd>
            </div>
            <div>
              <dt className="text-secondary-500">
                {row.surplusAmount > 0
                  ? t('operations:payments.transfers.resolveDialog.surplus')
                  : t('operations:payments.transfers.resolveDialog.shortfall')}
              </dt>
              <dd className="font-mono font-medium">
                {formatCurrency(row.surplusAmount > 0 ? row.surplusAmount : shortfall)}
              </dd>
            </div>
          </dl>
        </section>

        <fieldset className="space-y-2">
          <legend className="text-sm font-medium text-secondary-900">
            {t('operations:payments.transfers.resolveDialog.resolutionLabel')}
          </legend>
          <div className="space-y-2">
            {options.map(option => {
              const checked = resolution === option;
              return (
                <label
                  key={option}
                  className={`flex cursor-pointer items-start gap-3 rounded-lg border p-3 transition-colors ${
                    checked
                      ? 'border-primary-500 bg-primary-50/60'
                      : 'border-secondary-200 bg-white hover:border-secondary-300'
                  }`}
                >
                  <input
                    type="radio"
                    name="transfer-resolution"
                    value={option}
                    checked={checked}
                    onChange={() => {
                      setResolution(option);
                      setServerError(null);
                    }}
                    className="mt-0.5"
                    data-testid={`transfer-resolution-${option}`}
                  />
                  <span className="block text-sm">
                    <span className="block font-medium text-secondary-900">
                      {t(`operations:payments.transfers.resolveDialog.options.${option}`)}
                    </span>
                    <span className="block text-xs text-secondary-600">
                      {t(`operations:payments.transfers.resolveDialog.options.${option}Hint`)}
                    </span>
                  </span>
                </label>
              );
            })}
          </div>
        </fieldset>

        {resolution === 'void_deposit' && deposits.length > 0 && (
          <div className="space-y-1.5">
            <label
              htmlFor="transfer-resolve-deposit"
              className="block text-sm font-medium text-secondary-900"
            >
              {t('operations:payments.transfers.resolveDialog.depositLabel')}
            </label>
            <select
              id="transfer-resolve-deposit"
              value={voidDepositKey}
              onChange={event => setVoidDepositKey(event.target.value)}
              className="input w-full"
              data-testid="transfer-resolve-deposit-select"
            >
              {deposits.map(dep => {
                const key = dep.idempotencyKey ?? dep.auditLogId;
                const formattedAmount = formatCurrency(dep.verifiedAmount);
                const formattedDate = formatDateTime(dep.recordedAt);
                const label = dep.reference
                  ? t('operations:payments.transfers.resolveDialog.depositOptionWithRef', {
                      amount: formattedAmount,
                      reference: dep.reference,
                      date: formattedDate,
                    })
                  : t('operations:payments.transfers.resolveDialog.depositOption', {
                      amount: formattedAmount,
                      date: formattedDate,
                    });
                return (
                  <option key={dep.auditLogId} value={key}>
                    {label}
                  </option>
                );
              })}
            </select>
          </div>
        )}

        <div className="space-y-1.5">
          <label
            htmlFor="transfer-resolve-note"
            className="block text-sm font-medium text-secondary-900"
          >
            {t('operations:payments.transfers.resolveDialog.noteLabel')}
          </label>
          <textarea
            id="transfer-resolve-note"
            rows={3}
            value={note}
            onChange={event => {
              setNote(event.target.value);
              if (validationError) setValidationError(null);
            }}
            placeholder={t('operations:payments.transfers.resolveDialog.notePlaceholder')}
            className="input w-full"
            data-testid="transfer-resolve-note"
          />
          {validationError && (
            <p className="text-xs text-danger-600" role="alert">
              {validationError}
            </p>
          )}
        </div>

        {serverError && (
          <StatusStrip tone="danger" icon={AlertTriangle} title={serverError} role="alert" />
        )}
      </form>
    </Modal>
  );
}
