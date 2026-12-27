import { lazy, Suspense, useState } from 'react';
import { keepPreviousData } from '@tanstack/react-query';
import { LoaderCircle, Plus } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { ConfirmModal, Modal } from '@/components/form-controls/Modal';
import { useToast } from '@/components/feedback/ToastProvider';
import { ResourcePage } from '@/components/resources/ResourcePage';
import { useAuth } from '@/features/auth/AuthProvider';
import { ProviderCategoryAssignmentsModal } from '@/features/providers/ProviderCategoryAssignmentsModal';
import { createProviderColumns } from '@/features/providers/providerColumns';
import type { ProviderFormValues } from '@/features/providers/providerForm.types';
import { onErrorToast } from '@/lib/mutationHelpers';
import { extractServerErrorCode, translateServerError } from '@/lib/translateServerError';
import { useDebouncedValue } from '@/hooks/useDebouncedValue';
import { trpc } from '@/lib/trpc';
import { CATALOG_METADATA_INVALIDATIONS, invalidateGroups } from '@/lib/invalidateGroups';
import type { Category, City, Provider, UserRole } from '@/types';

const ProviderFormModal = lazy(() =>
  import('@/features/providers/ProviderFormModal').then(module => ({
    default: module.ProviderFormModal,
  }))
);

const ProviderPayablesModal = lazy(() =>
  import('@/features/providers/ProviderPayablesModal').then(module => ({
    default: module.ProviderPayablesModal,
  }))
);

function canManageProviders(role: UserRole | undefined): boolean {
  return role === 'admin';
}

export function ProvidersPage() {
  const { t } = useTranslation('settings');
  const { user } = useAuth();
  const toast = useToast();
  const utils = trpc.useUtils();
  const [isModalOpen, setIsModalOpen] = useState(false);
  const [modalInstanceKey, setModalInstanceKey] = useState(0);
  const [editingProvider, setEditingProvider] = useState<Provider | null>(null);
  const [providerToDelete, setProviderToDelete] = useState<Provider | null>(null);
  const [providerForCategories, setProviderForCategories] = useState<Provider | null>(null);
  const [providerForPayables, setProviderForPayables] = useState<Provider | null>(null);
  const [providerSearch, setProviderSearch] = useState('');
  const debouncedProviderSearch = useDebouncedValue(providerSearch.trim(), 200);

  const providersQuery = trpc.providers.list.useQuery(
    {
      page: 1,
      perPage: 50,
      ...(debouncedProviderSearch ? { search: debouncedProviderSearch } : {}),
    },
    { placeholderData: keepPreviousData }
  );
  const citiesQuery = trpc.cities.list.useQuery({ page: 1, perPage: 200 });
  const categoriesQuery = trpc.categories.tree.useQuery();
  const providerCategoryAssignmentsQuery = trpc.providers.listCategoryAssignments.useQuery(
    { providerId: providerForCategories?.id ?? '' },
    { enabled: !!providerForCategories?.id }
  );

  const createMutation = trpc.providers.create.useMutation({
    onSuccess: async () => {
      await utils.providers.list.invalidate();
      handleCloseModal();
      toast.success({ title: t('providers.toast.created') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'settings:providers.toast.createError' }),
  });
  const updateMutation = trpc.providers.update.useMutation({
    onSuccess: async () => {
      await invalidateGroups(utils, [...CATALOG_METADATA_INVALIDATIONS, u => u.providers.list]);
      handleCloseModal();
      toast.success({ title: t('providers.toast.updated') });
    },
    // refresh the cached list on a STALE_VERSION conflict.
    onError: onErrorToast(toast, t, {
      titleKey: 'settings:providers.toast.updateError',
      extra: (_description, error) => {
        if (extractServerErrorCode(error) === 'STALE_VERSION') {
          void invalidateGroups(utils, [...CATALOG_METADATA_INVALIDATIONS, u => u.providers.list]);
        }
      },
    }),
  });
  const deleteMutation = trpc.providers.delete.useMutation({
    onSuccess: async () => {
      await utils.providers.list.invalidate();
      setProviderToDelete(null);
      toast.success({ title: t('providers.toast.deleted') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'settings:providers.toast.deleteError' }),
  });
  const replaceCategoriesMutation = trpc.providers.replaceCategoryAssignments.useMutation({
    onSuccess: async () => {
      await Promise.all([
        utils.providers.list.invalidate(),
        utils.providers.listCategoryAssignments.invalidate(),
      ]);
      setProviderForCategories(null);
      toast.success({ title: t('providers.toast.updated') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'settings:providers.toast.updateError' }),
  });

  const canManage = canManageProviders(user?.role);
  const canDelete = user?.role === 'admin';
  const canManagePayables = user?.role === 'admin' || user?.role === 'manager';
  const providers = (providersQuery.data?.items ?? []).map(provider => ({
    ...provider,
    isActive: provider.isActive ?? false,
  })) as Provider[];
  const cities = (citiesQuery.data?.items ?? []).map(city => ({
    ...city,
    isActive: city.isActive ?? false,
  })) as City[];
  const categories = (categoriesQuery.data?.items ?? []) as Category[];

  function handleCloseModal() {
    setIsModalOpen(false);
    setEditingProvider(null);
    createMutation.reset();
    updateMutation.reset();
  }

  function handleCloseCategoryModal() {
    setProviderForCategories(null);
    replaceCategoriesMutation.reset();
  }

  function handleOpenCreate() {
    setEditingProvider(null);
    setModalInstanceKey(current => current + 1);
    setIsModalOpen(true);
  }

  function handleOpenEdit(provider: Provider) {
    setEditingProvider(provider);
    setModalInstanceKey(current => current + 1);
    setIsModalOpen(true);
  }

  function handleOpenCategories(provider: Provider) {
    setProviderForCategories(provider);
  }

  async function handleSubmit(values: ProviderFormValues) {
    const payload = {
      name: values.name.trim(),
      contactName: values.contactName.trim() || null,
      taxId: values.taxId.trim() || null,
      isElectronicInvoicer:
        values.isElectronicInvoicer === 'true'
          ? true
          : values.isElectronicInvoicer === 'false'
            ? false
            : null,
      taxIdTypeCode: values.taxIdTypeCode.trim() || null,
      taxIdCheckDigit: values.taxIdCheckDigit.trim() || null,
      isNonResident: values.isNonResident,
      personType: values.personType === '' ? null : values.personType,
      postalCode: values.postalCode.trim() || null,
      countryCode: values.countryCode.trim().toUpperCase() || null,
      email: values.email.trim() || null,
      phone: values.phone.trim() || null,
      address: values.address.trim() || null,
      cityId: values.cityId || null,
      isActive: values.isActive,
    };

    if (editingProvider) {
      await updateMutation.mutateAsync({
        id: editingProvider.id,
        // round-trip the loaded version for the concurrency guard.
        version: editingProvider.version,
        ...payload,
      });
      return;
    }

    await createMutation.mutateAsync({
      ...payload,
      contactName: payload.contactName ?? undefined,
      taxId: payload.taxId ?? undefined,
      email: payload.email ?? undefined,
      phone: payload.phone ?? undefined,
      address: payload.address ?? undefined,
      cityId: payload.cityId ?? undefined,
    });
  }

  async function handleSubmitCategories(categoryIds: string[]) {
    if (!providerForCategories) {
      return;
    }

    await replaceCategoriesMutation.mutateAsync({
      providerId: providerForCategories.id,
      categoryIds,
    });
  }

  const columns = createProviderColumns({
    t,
    canManage,
    canDelete,
    canManagePayables,
    onEdit: handleOpenEdit,
    onDelete: setProviderToDelete,
    onManageCategories: handleOpenCategories,
    onOpenPayables: setProviderForPayables,
  });

  return (
    <>
      <ResourcePage
        title={t('providers.title')}
        action={
          <button
            className="btn-primary flex items-center gap-2"
            onClick={handleOpenCreate}
            disabled={!canManage}
          >
            <Plus className="h-5 w-5" />
            {t('providers.add')}
          </button>
        }
        columns={columns}
        data={providers}
        isLoading={providersQuery.isLoading}
        error={
          providersQuery.error
            ? translateServerError(providersQuery.error, t, t('errors:server.unknown'))
            : null
        }
        searchPlaceholder={t('providers.search')}
        searchValue={providerSearch}
        onSearchChange={setProviderSearch}
        loadingMessage={t('providers.loading')}
        onRetry={() => {
          void providersQuery.refetch();
        }}
      />

      {isModalOpen ? (
        <Suspense
          fallback={
            <Modal
              isOpen
              onClose={handleCloseModal}
              title={t('providers.form.loadingTitle')}
              size="lg"
              closeOnBackdrop={false}
              closeOnEsc={false}
              showCloseButton={false}
            >
              <div
                className="flex min-h-52 flex-col items-center justify-center gap-3 text-center"
                role="status"
              >
                <LoaderCircle
                  className="h-6 w-6 animate-spin text-primary-700"
                  aria-hidden="true"
                />
                <p className="text-sm font-medium text-secondary-700">
                  {t('providers.form.loadingMessage')}
                </p>
              </div>
            </Modal>
          }
        >
          <ProviderFormModal
            key={`${editingProvider?.id ?? 'new-provider'}-${modalInstanceKey}`}
            isOpen
            provider={editingProvider}
            cities={cities}
            isSaving={createMutation.isPending || updateMutation.isPending}
            error={
              createMutation.error
                ? translateServerError(createMutation.error, t, t('providers.toast.createError'))
                : updateMutation.error
                  ? translateServerError(updateMutation.error, t, t('providers.toast.updateError'))
                  : null
            }
            onClose={handleCloseModal}
            onSubmit={handleSubmit}
          />
        </Suspense>
      ) : null}

      <ProviderCategoryAssignmentsModal
        key={`${providerForCategories?.id ?? 'provider-categories'}-${
          providerCategoryAssignmentsQuery.data?.categoryIds.join(',') ?? 'loading'
        }`}
        isOpen={!!providerForCategories && !!providerCategoryAssignmentsQuery.data}
        provider={providerForCategories}
        categories={categories}
        initialCategoryIds={providerCategoryAssignmentsQuery.data?.categoryIds ?? []}
        isSaving={replaceCategoriesMutation.isPending}
        error={
          replaceCategoriesMutation.error
            ? translateServerError(
                replaceCategoriesMutation.error,
                t,
                t('providers.toast.updateError')
              )
            : null
        }
        onClose={handleCloseCategoryModal}
        onSubmit={handleSubmitCategories}
      />

      {providerForPayables && (
        <Suspense fallback={null}>
          <ProviderPayablesModal
            key={providerForPayables.id}
            isOpen
            provider={providerForPayables}
            onClose={() => setProviderForPayables(null)}
          />
        </Suspense>
      )}

      <Modal
        isOpen={!!providerForCategories && providerCategoryAssignmentsQuery.isLoading}
        onClose={handleCloseCategoryModal}
        title={
          providerForCategories
            ? `${t('providers.categories.manage')} ${providerForCategories.name}`
            : t('providers.categories.title')
        }
        size="sm"
      >
        <div className="py-4 text-sm text-secondary-600">{t('providers.categories.loading')}</div>
      </Modal>

      <Modal
        isOpen={!!providerForCategories && !!providerCategoryAssignmentsQuery.error}
        onClose={handleCloseCategoryModal}
        title={
          providerForCategories
            ? `${t('providers.categories.manage')} ${providerForCategories.name}`
            : t('providers.categories.title')
        }
        size="sm"
      >
        <div className="py-4 text-sm text-danger-600">
          {providerCategoryAssignmentsQuery.error
            ? translateServerError(
                providerCategoryAssignmentsQuery.error,
                t,
                t('providers.categories.error')
              )
            : t('providers.categories.error')}
        </div>
      </Modal>

      <ConfirmModal
        isOpen={!!providerToDelete}
        title={t('providers.delete.title')}
        message={t('providers.delete.description')}
        confirmText={
          deleteMutation.isPending
            ? t('providers.delete.submitting')
            : t('providers.delete.confirm')
        }
        cancelText={t('providers.delete.cancel')}
        loading={deleteMutation.isPending}
        variant="danger"
        onConfirm={() => {
          if (providerToDelete) {
            deleteMutation.mutate({ id: providerToDelete.id });
          }
        }}
        onClose={() => {
          if (!deleteMutation.isPending) {
            setProviderToDelete(null);
          }
        }}
      />
    </>
  );
}
