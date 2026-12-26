import { useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ConfirmModal } from '@/components/form-controls/Modal';
import { useToast } from '@/components/feedback/ToastProvider';
import { useManagerApproval } from '@/features/approvals/useManagerApproval';
import { onErrorToast } from '@/lib/mutationHelpers';
import { extractServerErrorCode, translateServerError } from '@/lib/translateServerError';
import { trpc } from '@/lib/trpc';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { formatNumber } from '@/lib/utils';
import { CheckoutApprovalPanel } from './CheckoutApprovalPanel';

const MIN_REASON_LENGTH = 3;

/** The kitchen or the total moved while the dialog was open, so its preview is stale. */
const STALE_PREVIEW_CODES = new Set([
  'MANAGER_APPROVAL_REQUIRED',
  'MANAGER_APPROVAL_MISMATCH',
  'SALE_DISCARD_REASON_REQUIRED',
]);

interface DiscardDraftDialogProps {
  draft: { id: string; saleNumber: string } | null;
  title: string;
  /** Shown when nothing was prepared and everything returns to stock. */
  message: string;
  confirmText: string;
  errorTitleKey: string;
  onClose: () => void;
  onDiscarded: () => void | Promise<void>;
}

/** Discards a draft; one with prepared food or a printed precheck must say why. */
export function DiscardDraftDialog(props: DiscardDraftDialogProps) {
  if (!props.draft) return null;
  return <OpenDiscardDraftDialog key={props.draft.id} {...props} draft={props.draft} />;
}

function OpenDiscardDraftDialog({
  draft,
  title,
  message,
  confirmText,
  errorTitleKey,
  onClose,
  onDiscarded,
}: DiscardDraftDialogProps & { draft: NonNullable<DiscardDraftDialogProps['draft']> }) {
  const { t } = useTranslation(['sales', 'errors', 'common', 'kds']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const [reason, setReason] = useState('');
  const [reasonMissing, setReasonMissing] = useState(false);
  const reasonRef = useRef<HTMLTextAreaElement>(null);

  // gcTime 0: a cached answer could still promise a free discard.
  const previewQuery = trpc.sales.previewDiscard.useQuery(
    { saleId: draft.id },
    { staleTime: 0, gcTime: 0 }
  );
  const preview = previewQuery.data;
  const needsApproval = preview?.controlled === true && preview.approval.required;
  const needsReason = preview?.controlled === true && !needsApproval;

  const approval = useManagerApproval({
    action: 'sale_discard',
    resourceType: 'sale',
    resourceId: draft.id,
    summary: {
      label: draft.saleNumber,
      amount: preview?.amount,
      currencyCode: preview?.currencyCode,
    },
    enabled: needsApproval,
    matchAmount: true,
    // The request is filed for the current total, which may no longer be the previewed one.
    onRequested: () => void previewQuery.refetch(),
  });

  const discardMutation = useCriticalMutation('sales.discardDraft', {
    onSuccess: async () => {
      if (needsApproval) void utils.managerApprovals.mine.invalidate();
      await onDiscarded();
    },
    onError: onErrorToast(toast, t, {
      titleKey: errorTitleKey,
      extra: (_description, error) => {
        if (!STALE_PREVIEW_CODES.has(extractServerErrorCode(error) ?? '')) return;
        void previewQuery.refetch();
        if (needsApproval) void approval.refetch();
      },
    }),
  });

  const confirm = () => {
    if (needsReason && reason.trim().length < MIN_REASON_LENGTH) {
      setReasonMissing(true);
      reasonRef.current?.focus();
      return;
    }
    discardMutation.mutate({
      saleId: draft.id,
      ...(needsReason ? { reason: reason.trim() } : {}),
      ...(needsApproval && approval.approvalRequestId
        ? { approvalRequestId: approval.approvalRequestId }
        : {}),
    });
  };

  let resolvedMessage = message;
  if (previewQuery.error) {
    resolvedMessage = translateServerError(previewQuery.error, t, t('errors:server.unknown'));
  } else if (!preview) {
    resolvedMessage = t('sales:discardDialog.checking');
  } else if (preview.preparedLines.length > 0) {
    resolvedMessage = t('sales:discardDialog.prepared');
  } else if (preview.precheckPrinted) {
    resolvedMessage = t('sales:discardDialog.precheckOnly');
  }

  return (
    <ConfirmModal
      isOpen
      onClose={onClose}
      onConfirm={confirm}
      title={title}
      message={resolvedMessage}
      confirmText={confirmText}
      variant="danger"
      loading={discardMutation.isPending}
      confirmDisabled={!preview || previewQuery.isError || (needsApproval && !approval.allApproved)}
    >
      {preview && preview.preparedLines.length > 0 && (
        <ul
          className="card-inset space-y-1 px-4 py-3 text-sm text-secondary-900"
          data-testid="discard-prepared-lines"
        >
          {preview.preparedLines.map((line, index) => (
            <li key={index}>
              {formatNumber(line.quantity)} × {line.name}
            </li>
          ))}
        </ul>
      )}
      {needsReason && (
        <div>
          <label htmlFor="discard-draft-reason" className="label">
            {t('sales:discardDialog.reason')}
          </label>
          <textarea
            ref={reasonRef}
            id="discard-draft-reason"
            className="input mt-1 min-h-[96px]"
            maxLength={500}
            required
            aria-invalid={reasonMissing}
            aria-describedby={reasonMissing ? 'discard-draft-reason-error' : undefined}
            value={reason}
            onChange={event => {
              setReason(event.target.value);
              setReasonMissing(false);
            }}
          />
          {reasonMissing && (
            <p
              id="discard-draft-reason-error"
              role="alert"
              className="mt-1 text-sm text-danger-700"
            >
              {t('errors:server.SALE_DISCARD_REASON_REQUIRED')}
            </p>
          )}
        </div>
      )}
      {needsApproval && (
        <CheckoutApprovalPanel
          views={approval.views}
          isLoading={approval.isLoading}
          isHashing={false}
          isRequesting={approval.isRequesting}
          hasError={approval.error !== null}
          onRequest={approval.requestApproval}
          onRefresh={() => {
            void previewQuery.refetch();
            void approval.refetch();
          }}
        />
      )}
    </ConfirmModal>
  );
}
