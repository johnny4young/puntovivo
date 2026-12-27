import type { TFunction } from 'i18next';
import type { ExportColumn } from '@/services/export/exportService';
import { formatCurrency, formatDate, formatDateTime } from '@/lib/utils';
import type { QuotationListEntry } from '@/types';

export function getQuotationHistoryExportColumns(t: TFunction): ExportColumn<QuotationListEntry>[] {
  return [
    { key: 'quotationNumber', header: t('quotations:history.columns.number') },
    {
      key: 'createdAt',
      header: t('quotations:history.columns.createdAt'),
      formatter: value => formatDateTime(String(value ?? '')),
    },
    {
      key: 'customerName',
      header: t('quotations:history.columns.customer'),
      formatter: value =>
        typeof value === 'string' && value.length > 0
          ? value
          : t('quotations:history.customerNone'),
    },
    { key: 'siteName', header: t('quotations:history.columns.site') },
    { key: 'itemCount', header: t('quotations:history.columns.items') },
    {
      key: 'subtotal',
      header: t('quotations:history.columns.subtotal'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'taxAmount',
      header: t('quotations:history.columns.tax'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'total',
      header: t('quotations:history.columns.total'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'validUntil',
      header: t('quotations:history.columns.validUntil'),
      formatter: value => (value ? formatDate(String(value)) : '—'),
    },
    { key: 'status', header: t('quotations:history.columns.status') },
  ];
}
