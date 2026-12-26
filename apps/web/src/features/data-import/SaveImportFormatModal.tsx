import { AlertTriangle } from 'lucide-react';
import { useMemo, useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';

import { Modal, ModalButton } from '@/components/form-controls/Modal';
import {
  findProductImportSignatureConflicts,
  type SavedProductImportFormat,
} from './productImportProfiles';

interface SaveImportFormatModalProps {
  isOpen: boolean;
  onClose: () => void;
  headers: readonly string[];
  savedFormats: readonly SavedProductImportFormat[];
  validationErrors?: readonly string[] | undefined;
  isSaving: boolean;
  onSubmit: (name: string) => void;
}

export function SaveImportFormatModal({
  isOpen,
  onClose,
  headers,
  savedFormats,
  validationErrors = [],
  isSaving,
  onSubmit,
}: SaveImportFormatModalProps) {
  const { t } = useTranslation(['dataImportFormats', 'dataImport', 'common']);
  const [name, setName] = useState('');

  const trimmedName = name.trim();
  const hasValidationErrors = validationErrors.length > 0;
  const conflictLabels = useMemo(() => {
    const conflicts = findProductImportSignatureConflicts(headers, savedFormats);
    return conflicts.map(conflict =>
      conflict.kind === 'saved' ? conflict.name : t(`dataImport:profiles.options.${conflict.id}`)
    );
  }, [headers, savedFormats, t]);

  const handleClose = () => {
    if (isSaving) return;
    setName('');
    onClose();
  };

  const handleSubmit = (event?: FormEvent) => {
    event?.preventDefault();
    if (isSaving || trimmedName.length === 0 || hasValidationErrors) return;
    onSubmit(trimmedName);
  };

  return (
    <Modal
      isOpen={isOpen}
      onClose={handleClose}
      title={t('dataImportFormats:saveModal.title')}
      size="md"
      footer={
        <>
          <ModalButton onClick={handleClose} disabled={isSaving}>
            {t('common:actions.cancel')}
          </ModalButton>
          <ModalButton
            variant="primary"
            onClick={() => handleSubmit()}
            disabled={trimmedName.length === 0 || hasValidationErrors}
            pending={isSaving}
          >
            {isSaving ? t('dataImportFormats:actions.saving') : t('dataImportFormats:actions.save')}
          </ModalButton>
        </>
      }
    >
      <form onSubmit={handleSubmit} className="space-y-4">
        <div>
          <label htmlFor="save-import-format-name" className="label mb-2 block">
            {t('dataImportFormats:saveModal.nameLabel')}
          </label>
          <input
            id="save-import-format-name"
            type="text"
            value={name}
            maxLength={120}
            disabled={isSaving}
            placeholder={t('dataImportFormats:saveModal.namePlaceholder')}
            onChange={event => setName(event.target.value)}
            className="input w-full"
          />
        </div>

        <div className="space-y-2 rounded-xl border border-line bg-surface-2 p-3">
          <p className="text-xs font-semibold text-secondary-700">
            {t('dataImportFormats:saveModal.signatureLabel')}
          </p>
          <ul className="flex flex-wrap gap-1.5">
            {headers.map(header => (
              <li
                key={header}
                className="max-w-full break-all rounded-full border border-line bg-surface px-2.5 py-0.5 text-xs text-secondary-700"
              >
                {header}
              </li>
            ))}
          </ul>
        </div>

        {hasValidationErrors ? (
          <div
            role="alert"
            className="flex items-start gap-2 rounded-xl border border-danger-200 bg-danger-50 px-3.5 py-3 text-sm text-danger-800"
          >
            <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
            <div className="space-y-1">
              {validationErrors.map(message => (
                <p key={message}>{message}</p>
              ))}
            </div>
          </div>
        ) : null}

        {conflictLabels.length > 0 ? (
          <div
            role="status"
            className="flex items-start gap-2 rounded-xl border border-warning-200 bg-warning-50 px-3.5 py-3 text-sm text-warning-800"
          >
            <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
            <span>
              {t('dataImportFormats:saveModal.conflictWarning', {
                formats: conflictLabels.join(', '),
              })}
            </span>
          </div>
        ) : null}
      </form>
    </Modal>
  );
}
