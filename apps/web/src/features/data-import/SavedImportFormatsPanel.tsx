import { Bookmark, Pencil, Trash2 } from 'lucide-react';
import { useState, type FormEvent } from 'react';
import { useTranslation } from 'react-i18next';

import { useToast } from '@/components/feedback/ToastProvider';
import { ConfirmModal, Modal, ModalButton } from '@/components/form-controls/Modal';
import { Button } from '@/components/ui';
import { onErrorToast } from '@/lib/mutationHelpers';
import { extractServerErrorCode } from '@/lib/translateServerError';
import { trpc } from '@/lib/trpc';
import { PRODUCT_IMPORT_FIELDS } from './productImportMapping';
import type { SavedProductImportFormat } from './productImportProfiles';

export function SavedImportFormatsPanel() {
  const { t } = useTranslation(['dataImportFormats', 'dataImport', 'errors', 'common']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const listQuery = trpc.launchMigration.listProductImportFormats.useQuery();

  const [renameTarget, setRenameTarget] = useState<SavedProductImportFormat | null>(null);
  const [renameValue, setRenameValue] = useState('');
  const [deleteTarget, setDeleteTarget] = useState<SavedProductImportFormat | null>(null);
  const [deletingName, setDeletingName] = useState('');

  const formats = listQuery.data?.items ?? [];

  const renameMutation = trpc.launchMigration.updateProductImportFormat.useMutation({
    onSuccess: async result => {
      setRenameTarget(null);
      setRenameValue('');
      await utils.launchMigration.listProductImportFormats.invalidate();
      toast.success({
        title: t('dataImportFormats:toast.renamed', { name: result.format.name }),
      });
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'dataImportFormats:toast.updateError',
      extra: (_description, error) => {
        const code = extractServerErrorCode(error);
        if (code === 'STALE_VERSION' || code === 'PRODUCT_IMPORT_FORMAT_NOT_FOUND') {
          setRenameTarget(null);
          setRenameValue('');
          void utils.launchMigration.listProductImportFormats.invalidate();
        }
      },
    }),
  });

  const deleteMutation = trpc.launchMigration.deleteProductImportFormat.useMutation({
    onSuccess: async (_result, variables) => {
      const removedName =
        deletingName ||
        deleteTarget?.name ||
        formats.find(item => item.id === variables?.id)?.name ||
        '';
      setDeletingName('');
      setDeleteTarget(null);
      await utils.launchMigration.listProductImportFormats.invalidate();
      toast.success({
        title: t('dataImportFormats:toast.deleted', { name: removedName }),
      });
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'dataImportFormats:toast.deleteError',
      extra: (_description, error) => {
        setDeletingName('');
        const code = extractServerErrorCode(error);
        if (code === 'PRODUCT_IMPORT_FORMAT_NOT_FOUND' || code === 'STALE_VERSION') {
          setDeleteTarget(null);
          void utils.launchMigration.listProductImportFormats.invalidate();
        }
      },
    }),
  });

  const trimmedRename = renameValue.trim();

  const handleRenameSubmit = (event?: FormEvent) => {
    event?.preventDefault();
    if (!renameTarget || renameMutation.isPending || trimmedRename.length === 0) return;
    renameMutation.mutate({
      id: renameTarget.id,
      version: renameTarget.version,
      name: trimmedRename,
    });
  };

  return (
    <section className="card space-y-5 p-6" data-testid="saved-import-formats-panel">
      <div className="flex items-center justify-between gap-3">
        <h2 className="text-lg font-semibold text-secondary-900">
          {t('dataImportFormats:manage.title')}
        </h2>
      </div>

      {listQuery.isError ? (
        <div
          role="alert"
          className="rounded-xl border border-warning-200 bg-warning-50 px-4 py-3 text-sm text-warning-800"
        >
          {t('dataImportFormats:warnings.formatsLoadError')}
        </div>
      ) : formats.length === 0 ? (
        <div className="rounded-xl border border-dashed border-line bg-surface-2 p-8 text-center">
          <Bookmark className="mx-auto h-6 w-6 text-secondary-400" aria-hidden="true" />
          <p className="mt-3 text-sm font-semibold text-secondary-900">
            {t('dataImportFormats:manage.emptyTitle')}
          </p>
          <p className="mt-1 text-sm text-secondary-600">
            {t('dataImportFormats:manage.emptyDescription')}
          </p>
        </div>
      ) : (
        <ul className="space-y-3" data-testid="saved-import-formats-list">
          {formats.map(format => {
            const mappedPairs = PRODUCT_IMPORT_FIELDS.filter(field =>
              Boolean(format.mapping[field])
            );
            return (
              <li
                key={format.id}
                className="space-y-3 rounded-xl border border-line bg-surface p-4"
                data-testid={`saved-import-format-item-${format.id}`}
              >
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div>
                    <h3 className="text-base font-semibold text-secondary-900">{format.name}</h3>
                    <p className="mt-1 text-xs text-secondary-600">
                      {t('dataImportFormats:manage.decimalLabel')}:{' '}
                      {t(`dataImport:decimalFormats.${format.decimalFormat}`)}
                    </p>
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    <Button
                      type="button"
                      variant="outline"
                      onClick={() => {
                        setRenameTarget(format);
                        setRenameValue(format.name);
                      }}
                    >
                      <Pencil className="h-4 w-4" aria-hidden="true" />
                      {t('dataImportFormats:actions.rename')}
                    </Button>
                    <Button type="button" variant="outline" onClick={() => setDeleteTarget(format)}>
                      <Trash2 className="h-4 w-4" aria-hidden="true" />
                      {t('dataImportFormats:actions.delete')}
                    </Button>
                  </div>
                </div>

                <div className="space-y-1.5">
                  <p className="text-xs font-semibold text-secondary-700">
                    {t('dataImportFormats:manage.columnsLabel')}
                  </p>
                  <ul className="flex flex-wrap gap-1.5">
                    {mappedPairs.map(field => (
                      <li
                        key={field}
                        className="rounded-full border border-line bg-surface-2 px-2.5 py-0.5 text-xs text-secondary-700"
                      >
                        {t('dataImport:steps.map.pair', {
                          column: format.mapping[field],
                          field: t(`dataImport:fields.${field}`),
                        })}
                      </li>
                    ))}
                  </ul>
                </div>

                <p className="text-xs text-secondary-600">
                  <span className="font-semibold text-secondary-700">
                    {t('dataImportFormats:manage.signatureLabel')}:
                  </span>{' '}
                  {format.signature.join(', ')}
                </p>
              </li>
            );
          })}
        </ul>
      )}

      <Modal
        isOpen={renameTarget !== null}
        onClose={() => {
          if (!renameMutation.isPending) {
            setRenameTarget(null);
            setRenameValue('');
          }
        }}
        title={t('dataImportFormats:manage.renameTitle')}
        size="sm"
        footer={
          <>
            <ModalButton
              onClick={() => {
                setRenameTarget(null);
                setRenameValue('');
              }}
              disabled={renameMutation.isPending}
            >
              {t('common:actions.cancel')}
            </ModalButton>
            <ModalButton
              variant="primary"
              onClick={() => handleRenameSubmit()}
              disabled={trimmedRename.length === 0}
              pending={renameMutation.isPending}
            >
              {renameMutation.isPending
                ? t('dataImportFormats:actions.saving')
                : t('common:actions.save')}
            </ModalButton>
          </>
        }
      >
        <form onSubmit={handleRenameSubmit}>
          <label htmlFor="rename-import-format-name" className="label mb-2 block">
            {t('dataImportFormats:saveModal.nameLabel')}
          </label>
          <input
            id="rename-import-format-name"
            type="text"
            value={renameValue}
            maxLength={120}
            disabled={renameMutation.isPending}
            placeholder={t('dataImportFormats:saveModal.namePlaceholder')}
            onChange={event => setRenameValue(event.target.value)}
            className="input w-full"
          />
        </form>
      </Modal>

      <ConfirmModal
        isOpen={deleteTarget !== null}
        onClose={() => {
          if (!deleteMutation.isPending) {
            setDeleteTarget(null);
          }
        }}
        onConfirm={() => {
          if (deleteTarget && !deleteMutation.isPending) {
            setDeletingName(deleteTarget.name);
            deleteMutation.mutate({ id: deleteTarget.id });
          }
        }}
        title={t('dataImportFormats:manage.deleteTitle')}
        message={t('dataImportFormats:manage.deleteMessage', { name: deleteTarget?.name ?? '' })}
        confirmText={t('dataImportFormats:actions.delete')}
        variant="danger"
        loading={deleteMutation.isPending}
      />
    </section>
  );
}
