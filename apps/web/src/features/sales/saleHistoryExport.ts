import type { TFunction } from 'i18next';
import type { ExportColumn } from '@/services/export/exportService';
import { formatCurrency, formatDateTime } from '@/lib/utils';
import type { Sale } from '@/types';

export function getSaleHistoryExportColumns(t: TFunction): ExportColumn<Sale>[] {
  return [
    { key: 'saleNumber', header: t('sales:history.columns.saleNumber') },
    {
      key: 'createdAt',
      header: t('sales:history.columns.date'),
      formatter: value => formatDateTime(String(value ?? '')),
    },
    {
      key: 'customerName',
      header: t('sales:history.columns.customer'),
      formatter: value =>
        typeof value === 'string' && value.length > 0 ? value : t('sales:history.walkIn'),
    },
    {
      key: 'subtotal',
      header: t('sales:history.columns.subtotal'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'taxAmount',
      header: t('sales:history.columns.vat'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'total',
      header: t('sales:history.columns.total'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    { key: 'paymentMethod', header: t('sales:history.columns.paymentMethod') },
    { key: 'paymentStatus', header: t('sales:history.columns.paymentStatus') },
    { key: 'status', header: t('sales:history.columns.status') },
  ];
}
