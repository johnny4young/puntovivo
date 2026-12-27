import type { TFunction } from 'i18next';
import type { ExportColumn } from '@/services/export/exportService';
import { formatCurrency, formatDateTime } from '@/lib/utils';
import { getMovementDelta } from './inventoryMovementDelta';
import type { InitialInventoryEntry, InventoryMovement, InventoryStockItem } from '@/types';

export function getInventoryMovementExportColumns(
  t: TFunction
): ExportColumn<InventoryMovement>[] {
  return [
    {
      key: 'createdAt',
      header: t('inventory:table.date'),
      formatter: value => formatDateTime(String(value ?? '')),
    },
    { key: 'type', header: t('inventory:table.type') },
    {
      key: 'productName',
      header: t('inventory:table.product'),
      formatter: value =>
        typeof value === 'string' && value.length > 0 ? value : t('inventory:table.unknownProduct'),
    },
    {
      key: 'productSku',
      header: t('inventory:stock.details.sku'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'categoryName',
      header: t('inventory:stock.details.category'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'siteName',
      header: t('inventory:table.site'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'quantity',
      header: t('inventory:table.movement'),
      formatter: (_value, row) => String(getMovementDelta(row)),
    },
    { key: 'previousStock', header: t('inventory:table.previousStock') },
    { key: 'newStock', header: t('inventory:table.stockAfter') },
    {
      key: 'reference',
      header: t('inventory:table.reference'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'notes',
      header: t('inventory:table.notes'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
  ];
}

export function getInventoryStockExportColumns(t: TFunction): ExportColumn<InventoryStockItem>[] {
  return [
    { key: 'name', header: t('inventory:table.product') },
    { key: 'sku', header: t('inventory:stock.details.sku') },
    {
      key: 'categoryName',
      header: t('inventory:stock.details.category'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    { key: 'stock', header: t('inventory:stock.columns.stock') },
    { key: 'minStock', header: t('inventory:stock.columns.minStock') },
    {
      key: 'price',
      header: t('inventory:stock.columns.sellPrice'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'inventoryValue',
      header: t('inventory:stock.columns.valuation'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    {
      key: 'updatedAt',
      header: t('inventory:stock.columns.updated'),
      formatter: value => formatDateTime(String(value ?? '')),
    },
    {
      key: 'isLowStock',
      header: t('inventory:stock.columns.status'),
      formatter: value =>
        value ? t('inventory:stock.status.lowStock') : t('inventory:stock.status.healthy'),
    },
  ];
}

export function getInventoryEntryExportColumns(
  t: TFunction
): ExportColumn<InitialInventoryEntry>[] {
  return [
    {
      key: 'createdAt',
      header: t('inventory:table.date'),
      formatter: value => formatDateTime(String(value ?? '')),
    },
    { key: 'mode', header: t('inventory:table.mode') },
    {
      key: 'productName',
      header: t('inventory:table.product'),
      formatter: value =>
        typeof value === 'string' && value.length > 0 ? value : t('inventory:table.unknownProduct'),
    },
    {
      key: 'productSku',
      header: t('inventory:stock.details.sku'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
    {
      key: 'unitName',
      header: t('inventory:table.unit'),
      formatter: (_value, row) => row.unitAbbreviation ?? row.unitName ?? '-',
    },
    { key: 'quantity', header: t('inventory:table.countedQty') },
    { key: 'normalizedQuantity', header: t('inventory:table.normalized') },
    {
      key: 'cost',
      header: t('inventory:table.cost'),
      formatter: value => formatCurrency(Number(value ?? 0)),
    },
    { key: 'previousStock', header: t('inventory:table.previousStock') },
    { key: 'newStock', header: t('inventory:table.stockAfter') },
    {
      key: 'notes',
      header: t('inventory:table.notes'),
      formatter: value => (typeof value === 'string' && value.length > 0 ? value : '-'),
    },
  ];
}
