import type { TFunction } from 'i18next';
import type { ExportColumn } from '@/services/export/exportService';
import { formatCurrency } from '@/lib/utils';
import type { Product } from '@/types';

export function getProductExportColumns(t: TFunction): ExportColumn<Product>[] {
  return [
    { key: 'name', header: t('products:table.product') },
    { key: 'sku', header: t('products:table.sku') },
    {
      key: 'categoryName',
      header: t('products:table.category'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'providerName',
      header: t('products:table.provider'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'locationName',
      header: t('products:table.location'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'price',
      header: t('products:table.tier1'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'price2',
      header: t('products:table.tier2'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'price3',
      header: t('products:table.tier3'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    { key: 'stock', header: t('products:table.stock') },
    { key: 'minStock', header: t('products:table.minStock') },
    {
      key: 'tracksStock',
      header: t('products:table.tracksStock'),
      formatter: value => (value === false ? t('products:table.no') : t('products:table.yes')),
    },
    {
      key: 'isActive',
      header: t('products:table.status'),
      formatter: value => (value ? t('products:table.active') : t('products:table.inactive')),
    },
  ];
}
