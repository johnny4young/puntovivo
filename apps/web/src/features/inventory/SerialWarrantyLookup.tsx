import { useState } from 'react';
import { AlertTriangle, Search, ShieldCheck } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useToast } from '@/components/feedback/ToastProvider';
import { Button } from '@/components/ui';
import {
  INVENTORY_RESERVATION_INVALIDATIONS,
  invalidateCommittedGroups,
} from '@/lib/invalidateGroups';
import { onErrorToast } from '@/lib/mutationHelpers';
import { formatSystemNote } from '@/lib/systemNotes';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { formatCurrency } from '@/lib/utils';

export function SerialWarrantyLookup() {
  const { t } = useTranslation(['inventory', 'errors', 'common']);
  const utils = trpc.useUtils();
  const toast = useToast();
  const [draft, setDraft] = useState('');
  const [serialNumber, setSerialNumber] = useState('');
  const [defectiveTargetId, setDefectiveTargetId] = useState<string | null>(null);
  const [defectiveReason, setDefectiveReason] = useState('');
  const [defectiveError, setDefectiveError] = useState<string | null>(null);

  const lookup = trpc.productSerials.lookup.useQuery(
    {
      serialNumber: serialNumber || '__idle__',
    },
    {
      enabled: serialNumber.length > 0,
    }
  );

  const markDefectiveMutation = useCriticalMutation('productSerials.markDefective', {
    onSuccess: async () => {
      setDefectiveTargetId(null);
      setDefectiveReason('');
      setDefectiveError(null);
      toast.success({ title: t('serialLookup.defectiveDone') });
      await invalidateCommittedGroups(utils, [
        ...INVENTORY_RESERVATION_INVALIDATIONS,
        u => u.inventory.listBalancesBySite,
        u => u.purchases.getById,
        u => u.reports.profit.margin,
      ]);
    },
    onError: onErrorToast(toast, t, {
      extra: description => setDefectiveError(description),
    }),
  });

  const items = lookup.data?.items ?? [];

  const handleConfirmDefective = async (serialId: string) => {
    const trimmed = defectiveReason.trim();
    if (!trimmed || markDefectiveMutation.isPending) return;
    setDefectiveError(null);
    try {
      await markDefectiveMutation.mutateAsync({ serialId, reason: trimmed });
    } catch {
      // Handled in onError callback
    }
  };

  return (
    <section className="card p-5" aria-labelledby="serial-warranty-title">
      <div className="flex flex-col gap-4 lg:flex-row lg:items-end lg:justify-between">
        <div>
          <p className="page-kicker">{t('serialLookup.kicker')}</p>
          <h2
            id="serial-warranty-title"
            className="mt-2 flex items-center gap-2 text-lg font-semibold text-secondary-950"
          >
            <ShieldCheck className="h-5 w-5 text-primary-600" aria-hidden="true" />
            {t('serialLookup.title')}
          </h2>
        </div>
        <form
          className="flex w-full max-w-xl gap-2"
          onSubmit={event => {
            event.preventDefault();
            setDefectiveTargetId(null);
            setDefectiveReason('');
            setDefectiveError(null);
            setSerialNumber(draft.trim());
          }}
        >
          <label htmlFor="serial-warranty-search" className="sr-only">
            {t('serialLookup.inputLabel')}
          </label>
          <input
            id="serial-warranty-search"
            className="pv-input flex-1 font-mono"
            value={draft}
            onChange={event => setDraft(event.target.value)}
            placeholder={t('serialLookup.placeholder')}
          />
          <Button className="min-h-11" type="submit" disabled={!draft.trim()} variant="primary">
            <Search className="h-4 w-4" aria-hidden="true" />
            {t('serialLookup.search')}
          </Button>
        </form>
      </div>

      {serialNumber && lookup.isLoading && (
        <p className="mt-4 text-sm text-secondary-500" role="status">
          {t('serialLookup.loading')}
        </p>
      )}
      {serialNumber && lookup.error && (
        <p
          className="mt-4 rounded-xl border border-danger-200 bg-danger-50 px-4 py-3 text-sm text-danger-700"
          role="alert"
        >
          {translateServerError(lookup.error, t, t('errors:server.unknown'))}
        </p>
      )}
      {serialNumber && !lookup.isLoading && !lookup.error && items.length === 0 && (
        <p className="mt-4 rounded-xl border border-line bg-surface-2 px-4 py-3 text-sm text-secondary-600">
          {t('serialLookup.notFound', {
            serial: serialNumber,
          })}
        </p>
      )}
      {items.map(item => {
        // Draft, cancelled and voided rows remain in the immutable provenance
        // bridge for auditability, but they never established warranty ownership.
        const latestSale = item.history
          .filter(historyEntry => historyEntry.saleStatus === 'completed')
          .at(-1);
        const saleNumber = item.saleNumber ?? latestSale?.saleNumber;
        const customerName = item.customerName ?? latestSale?.customerName;
        const events = item.events ?? [];
        const canMarkDefective = Boolean(item.canMarkDefective);
        const isConfirmingDefective = defectiveTargetId === item.id;

        return (
          <div
            key={item.id}
            className="mt-4 space-y-4 rounded-xl border border-line bg-surface p-4"
          >
            <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
              <dl className="grid flex-1 gap-3 sm:grid-cols-2 lg:grid-cols-5">
                <div>
                  <dt className="text-xs text-secondary-500">{t('serialLookup.product')}</dt>
                  <dd className="font-medium text-secondary-950">{item.productName}</dd>
                  <dd className="font-mono text-xs text-secondary-600">{item.productSku}</dd>
                </div>
                <div>
                  <dt className="text-xs text-secondary-500">{t('serialLookup.status')}</dt>
                  <dd className="font-medium text-secondary-950">
                    {t(`serialLookup.statuses.${item.status}`)}
                  </dd>
                </div>
                <div>
                  <dt className="text-xs text-secondary-500">{t('table.site')}</dt>
                  <dd className="font-medium text-secondary-950">{item.currentSiteName}</dd>
                </div>
                <div>
                  <dt className="text-xs text-secondary-500">{t('serialLookup.sale')}</dt>
                  <dd className="font-medium text-secondary-950">
                    {saleNumber ?? t('serialLookup.noSale')}
                  </dd>
                  {customerName && <dd className="text-xs text-secondary-600">{customerName}</dd>}
                </div>
                <div>
                  <dt className="text-xs text-secondary-500">{t('serialLookup.warranty')}</dt>
                  <dd className="font-medium text-secondary-950">
                    {item.warrantyExpiresAt ?? t('serialLookup.noWarranty')}
                  </dd>
                </div>
              </dl>
              {canMarkDefective && !isConfirmingDefective && (
                <Button
                  type="button"
                  variant="secondary"
                  size="compact"
                  onClick={() => {
                    setDefectiveTargetId(item.id);
                    setDefectiveReason('');
                    setDefectiveError(null);
                  }}
                >
                  <AlertTriangle className="h-4 w-4" aria-hidden="true" />
                  {t('serialLookup.markDefective')}
                </Button>
              )}
            </div>

            {canMarkDefective && isConfirmingDefective && (
              <form
                className="space-y-3 rounded-lg border border-danger-200 bg-surface-2 p-3"
                onSubmit={event => {
                  event.preventDefault();
                  void handleConfirmDefective(item.id);
                }}
              >
                <p className="text-sm font-medium text-secondary-900">
                  {t('serialLookup.defectiveHint', { site: item.currentSiteName })}
                </p>
                <div className="space-y-1">
                  <label htmlFor={`serial-defective-reason-${item.id}`} className="label text-xs">
                    {t('purchases.reason')}
                  </label>
                  <input
                    id={`serial-defective-reason-${item.id}`}
                    className="pv-input w-full"
                    value={defectiveReason}
                    maxLength={500}
                    onChange={event => setDefectiveReason(event.target.value)}
                    placeholder={t('purchases.reason')}
                    disabled={markDefectiveMutation.isPending}
                  />
                </div>
                {defectiveError && (
                  <p className="text-sm text-danger-700" role="alert">
                    {defectiveError}
                  </p>
                )}
                <div className="flex flex-wrap items-center justify-end gap-2">
                  <Button
                    type="button"
                    variant="ghost"
                    size="compact"
                    disabled={markDefectiveMutation.isPending}
                    onClick={() => {
                      setDefectiveTargetId(null);
                      setDefectiveReason('');
                      setDefectiveError(null);
                    }}
                  >
                    {t('purchases.cancel')}
                  </Button>
                  <Button
                    type="submit"
                    variant="danger"
                    size="compact"
                    disabled={!defectiveReason.trim() || markDefectiveMutation.isPending}
                  >
                    {t('serialLookup.defectiveConfirm')}
                  </Button>
                </div>
              </form>
            )}

            {events.length > 0 && (
              <div className="border-t border-line pt-3">
                <h3 className="text-xs font-semibold uppercase tracking-wide text-secondary-500">
                  {t('serialLookup.history')}
                </h3>
                <ol className="mt-2 space-y-1.5 text-sm">
                  {events.map(event => (
                    <li
                      key={event.id}
                      className="flex flex-wrap items-baseline justify-between gap-2 rounded-lg bg-surface-2 px-3 py-2"
                    >
                      <div className="flex flex-wrap items-baseline gap-2">
                        <span className="font-medium text-secondary-950">
                          {event.eventType === 'returned_to_supplier'
                            ? t('serialLookup.statuses.returned_to_supplier')
                            : event.eventType === 'marked_defective'
                              ? t('serialLookup.statuses.defective')
                              : t(`serialLookup.${event.eventType}`)}
                        </span>
                        {event.purchaseNumber && (
                          <span className="font-mono text-xs text-secondary-700">
                            {event.purchaseNumber}
                          </span>
                        )}
                        {event.siteName && (
                          <span className="text-xs text-secondary-600">{event.siteName}</span>
                        )}
                        {event.reason &&
                          event.reason !== `Purchase ${event.purchaseNumber ?? ''}` && (
                            <span className="text-xs text-secondary-600">
                              · {formatSystemNote(event.reason, t)}
                            </span>
                          )}
                      </div>
                      <div className="flex items-baseline gap-3 text-xs text-secondary-600">
                        {event.unitCost != null && (
                          <span className="font-mono">{formatCurrency(event.unitCost)}</span>
                        )}
                        <span>{event.occurredAt.slice(0, 10)}</span>
                      </div>
                    </li>
                  ))}
                </ol>
              </div>
            )}
          </div>
        );
      })}
    </section>
  );
}
