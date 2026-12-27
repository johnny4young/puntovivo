import { useMemo } from 'react';
import { useTranslation } from 'react-i18next';
import type { DataTableColumnDef } from '@/components/tables/DataTable';
import { Eye, RotateCcw } from 'lucide-react';
import { DataTable } from '@/components/tables/DataTable';
import { TableErrorState } from '@/components/tables/TableErrorState';
import { TableLoadingState } from '@/components/tables/TableLoadingState';
import { TableExportActions } from '@/components/tables/TableExportActions';
import { Badge, type BadgeVariant } from '@/components/ui';
import { purchaseHistoryExportColumns } from '@/features/purchases/purchaseHistoryExport';
import { formatCurrency } from '@/lib/utils';
import type { Purchase } from '@/types';

const purchaseStatusTones: Record<Purchase['status'], BadgeVariant> = {
  draft: 'warning',
  completed: 'success',
  partial_returned: 'primary',
  returned: 'danger',
  voided: 'warning',
};

export type PurchaseFiscalStatusFilter =
  '' | 'none' | 'dse_pending' | 'dse_accepted' | 'dse_rejected' | 'xml_received';

interface PurchasesHistoryTableProps {
  purchases: Purchase[];
  isLoading: boolean;
  error: string | null;
  onRetry: () => void;
  canManageReturns: boolean;
  fiscalStatusFilter?: PurchaseFiscalStatusFilter;
  onFiscalStatusFilterChange?: (value: PurchaseFiscalStatusFilter) => void;
  onView: (purchaseId: string) => void;
  onReturn: (purchaseId: string) => void;
}

export function PurchasesHistoryTable({
  purchases,
  isLoading,
  error,
  onRetry,
  canManageReturns,
  fiscalStatusFilter = '',
  onFiscalStatusFilterChange,
  onView,
  onReturn,
}: PurchasesHistoryTableProps) {
  const { t } = useTranslation(['purchases', 'purchaseFiscal']);

  const columns = useMemo<DataTableColumnDef<Purchase>[]>(
    () => [
      {
        accessorKey: 'purchaseNumber',
        header: t('table.purchaseNumber'),
        size: 140,
        cell: ({ row }) => (
          <span className="font-mono font-medium text-primary-800">
            {row.original.purchaseNumber}
          </span>
        ),
      },
      // date / site / returns trimmed from the default table;
      // each stays reachable via the View detail modal (created, site,
      // supplier-returns summary + return history). Status keeps the return
      // state legible at a glance.
      {
        accessorKey: 'providerName',
        header: t('table.provider'),
        size: 220,
        cell: ({ row }) => row.original.providerName,
      },
      {
        accessorKey: 'status',
        header: t('table.status'),
        size: 120,
        cell: ({ row }) => (
          <Badge variant={purchaseStatusTones[row.original.status]}>
            {t(`status.${row.original.status}`)}
          </Badge>
        ),
      },
      {
        id: 'fiscalSupport',
        header: t('purchaseFiscal:history.column'),
        size: 140,
        cell: ({ row }) => {
          const summary = row.original.fiscalSummary;
          if (summary?.hasSupplierXml || summary?.supplierCufe) {
            return <Badge variant="info">{t('purchaseFiscal:history.badgeXmlReceived')}</Badge>;
          }
          if (summary?.dseStatus === 'accepted') {
            return <Badge variant="success">{t('purchaseFiscal:history.badgeDseAccepted')}</Badge>;
          }
          if (summary?.dseStatus === 'rejected') {
            return <Badge variant="danger">{t('purchaseFiscal:history.badgeDseRejected')}</Badge>;
          }
          if (summary?.dseStatus || summary?.hasPendingIntent) {
            return <Badge variant="warning">{t('purchaseFiscal:history.badgeDsePending')}</Badge>;
          }
          return <Badge variant="neutral">{t('purchaseFiscal:history.badgeNone')}</Badge>;
        },
      },
      {
        accessorKey: 'total',
        header: t('table.total'),
        size: 120,
        cell: ({ row }) => (
          <span className="font-medium">{formatCurrency(row.original.total)}</span>
        ),
      },
      {
        id: 'actions',
        header: t('table.actions'),
        size: 132,
        cell: ({ row }) => {
          const canReturnPurchase =
            canManageReturns &&
            (row.original.status === 'completed' || row.original.status === 'partial_returned');

          return (
            <div className="flex items-center justify-end gap-1">
              {canReturnPurchase && (
                <button
                  className="btn-ghost btn-icon h-8 w-8"
                  onClick={() => onReturn(row.original.id)}
                  aria-label={t('table.returnItems', { number: row.original.purchaseNumber })}
                  title={t('table.returnItemsTitle')}
                >
                  <RotateCcw className="h-4 w-4" />
                </button>
              )}
              <button
                className="btn-ghost btn-icon h-8 w-8"
                onClick={() => onView(row.original.id)}
                aria-label={t('table.viewPurchase', { number: row.original.purchaseNumber })}
                title={t('table.viewPurchaseTitle')}
              >
                <Eye className="h-4 w-4" />
              </button>
            </div>
          );
        },
      },
    ],
    [canManageReturns, onReturn, onView, t]
  );

  return (
    <div className="card p-6">
      {isLoading && <TableLoadingState message={t('table.loading')} rowCount={6} />}
      {error && <TableErrorState title={t('table.loadError')} message={error} onRetry={onRetry} />}
      {!isLoading && !error && (
        <div className="space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-3">
            {onFiscalStatusFilterChange && (
              <label className="flex items-center gap-2 text-sm text-secondary-600">
                <span className="sr-only">{t('purchaseFiscal:history.filterLabel')}</span>
                <select
                  className="input h-9 w-auto min-w-[190px]"
                  aria-label={t('purchaseFiscal:history.filterLabel')}
                  value={fiscalStatusFilter}
                  onChange={event =>
                    onFiscalStatusFilterChange(event.target.value as PurchaseFiscalStatusFilter)
                  }
                  data-testid="purchases-fiscal-status-filter"
                >
                  <option value="">{t('purchaseFiscal:history.filterAll')}</option>
                  <option value="none">{t('purchaseFiscal:history.filterNone')}</option>
                  <option value="dse_pending">
                    {t('purchaseFiscal:history.filterDsePending')}
                  </option>
                  <option value="dse_accepted">
                    {t('purchaseFiscal:history.filterDseAccepted')}
                  </option>
                  <option value="dse_rejected">
                    {t('purchaseFiscal:history.filterDseRejected')}
                  </option>
                  <option value="xml_received">
                    {t('purchaseFiscal:history.filterXmlReceived')}
                  </option>
                </select>
              </label>
            )}
            <TableExportActions
              data={purchases}
              columns={purchaseHistoryExportColumns}
              filename="purchase-history"
              title={t('table.exportTitle')}
            />
          </div>
          <DataTable
            columns={columns}
            data={purchases}
            searchKey="purchaseNumber"
            searchPlaceholder={t('table.searchPlaceholder')}
            pageSize={8}
            // Enter / Space on the focused row opens the
            // purchase detail modal, mirroring the row's Eye button click.
            onRowActivate={row => onView(row.id)}
          />
        </div>
      )}
    </div>
  );
}
