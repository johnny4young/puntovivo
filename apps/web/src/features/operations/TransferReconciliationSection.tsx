/**
 * transfer reconciliation subsection of the Payments tab.
 *
 * A subsection, not a dashboard: it mounts inside `PaymentHealthPanel` and
 * renders under the same `.card` / `.pv-kpis` / `.pv-table` recipes as the
 * panels around it. Nothing here reads or writes a table of its own — every
 * figure comes from a procedure the server already exposes:
 *
 * - tender status counts, open/expired/unlinked presentations and deposit
 *   metrics ← `payments.transferReconciliation`;
 * - the tender rows ← the same read (`rows`), which already carry the
 *   accumulated `appliedAmount` and the `surplusAmount` per tender.
 *
 * Recording money reuses `ManualDepositDialog`: the row is adapted into a
 *    `ManualDepositTender` and handed to `ManualDepositDialog` over
 *    `useManualDeposit`, so deposits, accumulation and the confirmation verdict
 *    stay server-owned. The client never sums deposits.
 *
 * @module features/operations/TransferReconciliationSection
 */
import { lazy, Suspense, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  AlertTriangle,
  Banknote,
  CheckCircle2,
  CircleSlash,
  Clock,
  HandCoins,
  PackageCheck,
  QrCode,
  Scale,
  ScanLine,
  Wallet,
  XCircle,
} from 'lucide-react';
import { EmptyState } from '@/components/feedback/EmptyState';
import { TablePagination } from '@/components/tables/TablePagination';
import { usePaginatedRows } from '@/components/tables/usePaginatedRows';
import { Badge, Button, KpiTile, StatusStrip } from '@/components/ui';
import { ManualDepositDialog } from '@/features/sales/ManualDepositDialog';
import { useManualDeposit, type ManualDepositTender } from '@/features/sales/useManualDeposit';
import { translateServerError } from '@/lib/translateServerError';
import { formatCurrency, formatDateTime } from '@/lib/utils';
import { trpc } from '@/lib/trpc';
import { transferConfirmationTone } from './paymentHealthPresentation';
import {
  availableTransferResolutions,
  deriveTransferBuckets,
  startOfLocalDayIso,
  toManualDepositTender,
  TRANSFER_ROW_LIMIT,
  type TransferReconciliationRow,
} from './transferReconciliationPresentation';

/** A hook-safe tender used while no row is selected. */
const NO_TENDER: ManualDepositTender = { saleId: '', salePaymentId: '', expectedAmount: 0 };

const ResolveTransferDialog = lazy(() =>
  import('./ResolveTransferDialog').then(module => ({ default: module.ResolveTransferDialog }))
);

export function TransferReconciliationSection(): React.ReactElement {
  const { t } = useTranslation('operations');
  const [selectedTarget, setSelectedTarget] = useState<TransferReconciliationRow | null>(null);
  const [resolveTarget, setResolveTarget] = useState<TransferReconciliationRow | null>(null);

  const transferQuery = trpc.payments.transferReconciliation.useQuery(
    // Counters cover today; the rows keep every pending tender, whatever its day.
    { limit: TRANSFER_ROW_LIMIT, countersFrom: startOfLocalDayIso() },
    { staleTime: 30_000, refetchInterval: 30_000 }
  );
  const rows = useMemo(() => transferQuery.data?.rows ?? [], [transferQuery.data]);
  const totals = transferQuery.data ? deriveTransferBuckets(transferQuery.data) : null;
  const pagination = usePaginatedRows(rows, 8);

  // Keep the latest live snapshot of the picked row so settling out of `rows`
  // never snaps the still-open dialog back to the initial click snapshot.
  const liveSelectedRow = selectedTarget
    ? (rows.find(row => row.salePaymentId === selectedTarget.salePaymentId) ?? null)
    : null;
  if (liveSelectedRow && liveSelectedRow !== selectedTarget) {
    setSelectedTarget(liveSelectedRow);
  }
  const depositTarget = liveSelectedRow ?? selectedTarget;
  const depositTender = depositTarget ? toManualDepositTender(depositTarget) : NO_TENDER;
  const deposit = useManualDeposit({
    siteId: depositTarget?.siteId ?? '',
    tender: depositTender,
    enabled: depositTarget !== null && Boolean(depositTarget.siteId),
  });

  const statusLabel = (status: string | null): string =>
    status
      ? t(`payments.transfers.status.${status}`, { defaultValue: status })
      : t('payments.transfers.status.missing');

  return (
    <section className="card space-y-5 p-6" data-testid="transfer-reconciliation">
      <header>
        <p className="pv-kicker">{t('payments.transfers.kicker')}</p>
        <h3 className="pv-title text-lg">{t('payments.transfers.title')}</h3>
      </header>

      {transferQuery.isLoading && (
        <p className="text-sm text-secondary-500">{t('common.loading')}</p>
      )}

      {transferQuery.error && (
        <StatusStrip
          tone="danger"
          icon={AlertTriangle}
          title={translateServerError(transferQuery.error, t, t('common.errorGeneric'))}
          role="alert"
        />
      )}

      {totals && (
        <>
          <div className="space-y-3">
            <p className="pv-kicker">{t('payments.transfers.countersTitle')}</p>
            <div className="pv-kpis grid grid-cols-2 md:grid-cols-3 xl:grid-cols-5">
              <div className="contents" data-testid="transfer-bucket-reported">
                <KpiTile
                  icon={HandCoins}
                  label={t('payments.transfers.buckets.reported')}
                  value={String(totals.reported)}
                  tone={totals.reported > 0 ? 'primary' : 'ink'}
                />
              </div>
              <div className="contents" data-testid="transfer-bucket-confirmed">
                <KpiTile
                  icon={CheckCircle2}
                  label={t('payments.transfers.buckets.confirmed')}
                  value={String(totals.confirmed)}
                  context={t('payments.transfers.bucketHints.confirmed')}
                  tone="success"
                />
              </div>
              <div className="contents" data-testid="transfer-bucket-rejected">
                <KpiTile
                  icon={XCircle}
                  label={t('payments.transfers.buckets.rejected')}
                  value={String(totals.rejected)}
                  tone={totals.rejected > 0 ? 'danger' : 'ink'}
                />
              </div>
              <div className="contents" data-testid="transfer-bucket-awaitingReconciliation">
                <KpiTile
                  icon={Scale}
                  label={t('payments.transfers.buckets.awaitingReconciliation')}
                  value={String(totals.awaitingReconciliation)}
                  tone={totals.awaitingReconciliation > 0 ? 'warning' : 'success'}
                />
              </div>
              <div className="contents" data-testid="transfer-bucket-pending">
                <KpiTile
                  icon={Clock}
                  label={t('payments.transfers.buckets.pending')}
                  value={String(totals.pending)}
                  tone="ink"
                />
              </div>
            </div>
          </div>

          <div className="space-y-3">
            <p className="pv-kicker">{t('payments.transfers.derivedTitle')}</p>
            <div className="pv-kpis grid grid-cols-2 md:grid-cols-3 xl:grid-cols-6">
              <div className="contents" data-testid="transfer-bucket-pendingPresentations">
                <KpiTile
                  icon={QrCode}
                  label={t('payments.transfers.buckets.pendingPresentations')}
                  value={String(totals.pendingPresentations)}
                  tone="primary"
                />
              </div>
              <div className="contents" data-testid="transfer-bucket-expiredPresentations">
                <KpiTile
                  icon={CircleSlash}
                  label={t('payments.transfers.buckets.expiredPresentations')}
                  value={String(totals.expiredPresentations)}
                  context={t('payments.transfers.bucketHints.expiredPresentations')}
                  tone={totals.expiredPresentations > 0 ? 'warning' : 'success'}
                />
              </div>
              <div className="contents" data-testid="transfer-bucket-unlinkedPresentations">
                <KpiTile
                  icon={ScanLine}
                  label={t('payments.transfers.buckets.unlinkedPresentations')}
                  value={String(totals.unlinkedPresentations)}
                  context={t('payments.transfers.bucketHints.unlinkedPresentations')}
                  tone="ink"
                />
              </div>
              <div className="contents" data-testid="transfer-bucket-partialDeposits">
                <KpiTile
                  icon={Banknote}
                  label={t('payments.transfers.buckets.partialDeposits')}
                  value={String(totals.partialOrMultipleDeposits)}
                  context={t('payments.transfers.bucketHints.partialDeposits')}
                  tone="ink"
                />
              </div>
              <div className="contents" data-testid="transfer-bucket-excess">
                <KpiTile
                  icon={AlertTriangle}
                  label={t('payments.transfers.buckets.excess')}
                  value={String(totals.excessTenders)}
                  tone={totals.excessTenders > 0 ? 'warning' : 'success'}
                />
              </div>
              <div className="contents" data-testid="transfer-bucket-unappliedAmount">
                <KpiTile
                  icon={Wallet}
                  label={t('payments.transfers.buckets.unappliedAmount')}
                  value={formatCurrency(totals.unappliedAmount)}
                  context={t('payments.transfers.bucketHints.unappliedAmount')}
                  tone={totals.unappliedAmount > 0 ? 'warning' : 'success'}
                  mono
                />
              </div>
            </div>
          </div>

          {rows.length === 0 ? (
            <EmptyState
              icon={PackageCheck}
              title={t('payments.transfers.emptyTitle')}
              description={t('payments.transfers.emptyState')}
            />
          ) : (
            <div className="space-y-3">
              <div className="overflow-x-auto">
                <table className="pv-table">
                  <thead>
                    <tr>
                      <th>{t('payments.transfers.columns.sale')}</th>
                      <th>{t('payments.transfers.columns.reference')}</th>
                      <th className="num">{t('payments.transfers.columns.amount')}</th>
                      <th className="num">{t('payments.transfers.columns.applied')}</th>
                      <th className="num">{t('payments.transfers.columns.surplus')}</th>
                      <th>{t('payments.transfers.columns.status')}</th>
                      <th>{t('payments.transfers.columns.createdAt')}</th>
                      <th className="num">{t('payments.transfers.columns.actions')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {pagination.pageRows.map(row => {
                      const noSite = !row.siteId;
                      const blocked = !deposit.canDeposit || noSite;
                      const disabledReason = !deposit.canDeposit
                        ? t('payments.transfers.actions.noPermission')
                        : noSite
                          ? t('payments.transfers.actions.noSite')
                          : undefined;
                      return (
                        <tr key={row.salePaymentId}>
                          <td>{row.saleNumber ?? '—'}</td>
                          <td className="break-all">{row.reference ?? '—'}</td>
                          <td className="num">{formatCurrency(row.amount)}</td>
                          <td className="num">{formatCurrency(row.appliedAmount)}</td>
                          <td className="num">{formatCurrency(row.surplusAmount)}</td>
                          <td>
                            <Badge
                              variant={transferConfirmationTone(row.confirmationStatus)}
                              marker="dot"
                            >
                              {statusLabel(row.confirmationStatus)}
                            </Badge>
                          </td>
                          <td className="muted">{formatDateTime(row.createdAt)}</td>
                          <td>
                            <div className="flex flex-wrap items-center justify-end gap-1.5">
                              {availableTransferResolutions(row).length > 0 && (
                                <Button
                                  type="button"
                                  size="compact"
                                  disabled={blocked}
                                  title={disabledReason}
                                  aria-description={disabledReason}
                                  onClick={() => {
                                    if (blocked) return;
                                    setResolveTarget(row);
                                  }}
                                  data-testid={`transfer-resolve-${row.salePaymentId}`}
                                  variant="outline"
                                >
                                  <Scale aria-hidden="true" />
                                  {t('payments.transfers.actions.resolve')}
                                </Button>
                              )}
                              <Button
                                type="button"
                                size="compact"
                                disabled={blocked}
                                title={disabledReason}
                                aria-description={disabledReason}
                                onClick={() => {
                                  if (blocked) return;
                                  setSelectedTarget(row);
                                }}
                                data-testid={`transfer-deposit-${row.salePaymentId}`}
                                variant="ghost"
                              >
                                <HandCoins aria-hidden="true" />
                                {t('payments.transfers.actions.deposit')}
                              </Button>
                            </div>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
              {pagination.hasPagination && (
                <TablePagination
                  page={pagination.page}
                  pageCount={pagination.pageCount}
                  total={pagination.total}
                  rangeStart={pagination.rangeStart}
                  rangeEnd={pagination.rangeEnd}
                  onPageChange={pagination.setPage}
                />
              )}
            </div>
          )}
        </>
      )}

      <ManualDepositDialog
        isOpen={depositTarget !== null}
        onClose={() => setSelectedTarget(null)}
        tender={depositTender}
        deposit={deposit}
      />
      {resolveTarget !== null && (
        <Suspense fallback={null}>
          <ResolveTransferDialog
            key={resolveTarget.salePaymentId}
            row={resolveTarget}
            onClose={() => setResolveTarget(null)}
          />
        </Suspense>
      )}
    </section>
  );
}
