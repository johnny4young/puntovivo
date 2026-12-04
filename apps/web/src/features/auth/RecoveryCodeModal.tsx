import { useState } from 'react';
import { useForm } from 'react-hook-form';
import { useTranslation } from 'react-i18next';
import { Check, Copy, Download, Printer } from 'lucide-react';
import { RECOVERY_CODE_BATCH_SIZE } from '@puntovivo/shared/account-recovery';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { useAuth } from './AuthProvider';
import { downloadRecoveryCodes, printRecoveryCodes } from './recoveryCodeBackup';
import { useConfirmRecoveryCodes } from './useConfirmRecoveryCodes';

interface RecoveryCodeModalProps {
  onClose: () => void;
  onGenerated?: () => void;
}

export function RecoveryCodeModal({ onClose, onGenerated }: RecoveryCodeModalProps) {
  const { t, i18n } = useTranslation(['recovery', 'auth', 'errors']);
  const { user } = useAuth();
  const utils = trpc.useUtils();
  const status = trpc.auth.recoveryCodeStatus.useQuery();
  const generate = trpc.auth.generateRecoveryCode.useMutation({
    onSuccess: () => utils.auth.recoveryCodeStatus.invalidate(),
  });
  const confirmCodes = useConfirmRecoveryCodes();
  const [codes, setCodes] = useState<string[] | null>(null);
  const [copied, setCopied] = useState(false);
  const form = useForm<{ currentPassword: string }>({ defaultValues: { currentPassword: '' } });

  const submit = form.handleSubmit(async ({ currentPassword }) => {
    const result = await generate.mutateAsync({ currentPassword }).catch(() => null);
    if (!result) return;
    form.reset();
    const generatedCodes =
      Array.isArray(result.codes) && result.codes.length > 0 ? result.codes : [result.code];
    setCodes(generatedCodes);
    onGenerated?.();
  });

  const confirmSaved = async () => {
    const confirmed = await confirmCodes.mutateAsync().then(
      () => true,
      () => false
    );
    if (confirmed) onClose();
  };

  const backupMeta = () => ({
    heading: t('recovery:modal.fileHeading'),
    email: user?.email ?? '',
    date: new Date().toLocaleDateString(i18n.language),
    note: t('recovery:modal.saveIt'),
  });

  const copy = async () => {
    if (!codes?.length) return;
    try {
      await navigator.clipboard.writeText(codes.join('\n'));
      setCopied(true);
    } catch {
      setCopied(false);
    }
  };

  const download = () => {
    if (!codes?.length) return;
    downloadRecoveryCodes(codes, backupMeta());
  };

  const print = () => {
    if (!codes?.length) return;
    void printRecoveryCodes(codes, backupMeta(), { useElectronBridge: true });
  };

  const configuredAt = status.data?.createdAt
    ? new Date(status.data.createdAt).toLocaleDateString(i18n.language)
    : null;
  const remainingCount = status.data?.remainingCount ?? (status.data?.configured ? 1 : 0);
  const batchSize = status.data?.batchSize ?? RECOVERY_CODE_BATCH_SIZE;
  const confirmed = status.data?.confirmed ?? Boolean(status.data?.configured);

  return (
    <Modal
      isOpen
      onClose={onClose}
      title={t('auth:recoveryCode.title')}
      closeOnBackdrop={codes === null}
      footer={
        codes ? (
          <>
            <ModalButton onClick={() => void copy()}>
              {copied ? <Check className="h-4 w-4" /> : <Copy className="h-4 w-4" />}
              {copied ? t('recovery:modal.copied') : t('recovery:modal.copy')}
            </ModalButton>
            <ModalButton onClick={download}>
              <Download className="h-4 w-4" />
              {t('recovery:modal.download')}
            </ModalButton>
            <ModalButton onClick={print}>
              <Printer className="h-4 w-4" />
              {t('recovery:modal.print')}
            </ModalButton>
            <ModalButton
              variant="primary"
              onClick={() => void confirmSaved()}
              pending={confirmCodes.isPending}
            >
              {confirmCodes.isPending
                ? t('recovery:confirm.pending')
                : t('recovery:confirm.action')}
            </ModalButton>
          </>
        ) : (
          <>
            <ModalButton onClick={onClose} disabled={generate.isPending}>
              {t('recovery:modal.cancel')}
            </ModalButton>
            <ModalButton variant="primary" onClick={submit} pending={generate.isPending}>
              {generate.isPending ? t('recovery:modal.generating') : t('recovery:modal.generate')}
            </ModalButton>
          </>
        )
      }
    >
      {codes ? (
        <div className="space-y-4">
          <p className="text-sm text-fg2">{t('recovery:modal.saveIt')}</p>
          <ol
            data-testid="recovery-code-value"
            className="card-inset grid gap-2 px-4 py-4 font-mono text-[13px] tracking-[0.06em] text-secondary-950 sm:grid-cols-2"
          >
            {codes.map((item, index) => (
              <li
                key={item}
                data-testid={`recovery-code-item-${index}`}
                className="select-all whitespace-nowrap rounded-lg border border-line bg-surface px-2.5 py-2 text-center"
              >
                {item}
              </li>
            ))}
          </ol>
          {confirmCodes.isError && (
            <p role="alert" className="text-sm text-danger-600">
              {t('recovery:confirm.error')}
            </p>
          )}
        </div>
      ) : (
        <form className="space-y-4" onSubmit={submit}>
          <p className="text-sm text-fg2">
            {t('recovery:modal.description', { count: RECOVERY_CODE_BATCH_SIZE })}
          </p>
          {configuredAt && (
            <p className="text-sm text-fg2">
              {confirmed
                ? t('recovery:modal.configuredOn', {
                    date: configuredAt,
                    remaining: remainingCount,
                    total: batchSize,
                  })
                : t('recovery:modal.unconfirmedOn', { date: configuredAt })}
            </p>
          )}
          <div>
            <label htmlFor="recovery-code-current-password" className="label">
              {t('auth:changePassword.currentPassword')}
            </label>
            <input
              id="recovery-code-current-password"
              type="password"
              autoComplete="current-password"
              className="input mt-1"
              {...form.register('currentPassword', {
                required: t('auth:changePassword.currentRequired'),
              })}
            />
            {form.formState.errors.currentPassword && (
              <p className="mt-1 text-sm text-danger-600">
                {form.formState.errors.currentPassword.message}
              </p>
            )}
          </div>
          {generate.error && (
            <p role="alert" className="text-sm text-danger-600">
              {translateServerError(generate.error, t, t('recovery:modal.error'))}
            </p>
          )}
        </form>
      )}
    </Modal>
  );
}
