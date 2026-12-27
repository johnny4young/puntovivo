import type { TFunction } from 'i18next';
import type { ExportColumn } from '@/services/export/exportService';
import { formatCurrency, formatDateTime } from '@/lib/utils';
import type { Purchase } from '@/types';

export function getPurchaseHistoryExportColumns(t: TFunction): ExportColumn<Purchase>[] {
  return [
    { key: 'purchaseNumber', header: t('purchases:table.purchaseNumber') },
    {
      key: 'status',
      header: t('purchases:table.status'),
      formatter: value => String(value ?? '').replace(/_/g, ' '),
    },
    {
      key: 'createdAt',
      header: t('purchases:table.date'),
      formatter: value => formatDateTime(String(value ?? '')),
    },
    {
      key: 'providerName',
      header: t('purchases:table.provider'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'siteName',
      header: t('purchases:table.site'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'subtotal',
      header: t('purchases:table.subtotal'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'total',
      header: t('purchases:table.total'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'returnedAmount',
      header: t('purchases:table.returnedAmount'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'returnedAt',
      header: t('purchases:table.latestReturn'),
      formatter: value => (value ? formatDateTime(String(value)) : '-'),
    },
    {
      key: 'latestReturnReason',
      header: t('purchases:table.latestReturnNote'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'latestReturnCreatedByName',
      header: t('purchases:table.latestReturnBy'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'notes',
      header: t('purchases:table.notes'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
  ];
}
