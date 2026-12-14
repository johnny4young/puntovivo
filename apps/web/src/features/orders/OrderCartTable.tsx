import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { MIN_OPERATIONAL_QUANTITY } from '@puntovivo/shared/unit-math';
import { Trash2 } from 'lucide-react';
import { formatCurrency } from '@/lib/utils';
import {
  getOrderLineTotal,
  getOrderNormalizedQuantity,
  type OrderCartItem,
} from '@/features/orders/orderCart';

interface OrderCartTableProps {
  items: OrderCartItem[];
  onQuantityChange: (itemKey: string, quantity: number) => void;
  onCostChange: (itemKey: string, costPerUnit: number) => void;
  onRemove: (itemKey: string) => void;
}

export function OrderCartTable({
  items,
  onQuantityChange,
  onCostChange,
  onRemove,
}: OrderCartTableProps) {
  const { t } = useTranslation('orders');
  // Typed text per line, so the field can be emptied and retyped; the cart only sees valid quantities.
  const [quantityDrafts, setQuantityDrafts] = useState<Record<string, string>>({});
  const clearQuantityDraft = (itemKey: string) =>
    setQuantityDrafts(previous => {
      if (!(itemKey in previous)) return previous;
      const next = { ...previous };
      delete next[itemKey];
      return next;
    });

  if (items.length === 0) {
    return (
      <div className="rounded-xl border border-dashed border-secondary-300 bg-secondary-50 px-4 py-10 text-center text-sm text-secondary-500">
        {t('cart.empty')}
      </div>
    );
  }

  return (
    <div className="overflow-hidden rounded-xl border border-secondary-200">
      <div className="overflow-x-auto">
        <table className="min-w-full divide-y divide-secondary-200">
          <thead className="bg-secondary-50">
            <tr className="text-left text-xs font-semibold uppercase tracking-wide text-secondary-500">
              <th className="px-4 py-3">{t('cart.product')}</th>
              <th className="px-4 py-3">{t('cart.qty')}</th>
              <th className="px-4 py-3">{t('cart.costPerUnit')}</th>
              <th className="px-4 py-3">{t('cart.baseUnits')}</th>
              <th className="px-4 py-3">{t('cart.lineTotal')}</th>
              <th className="px-4 py-3" />
            </tr>
          </thead>
          <tbody className="divide-y divide-secondary-200 bg-surface">
            {items.map(item => (
              <tr key={item.key}>
                <td className="px-4 py-3">
                  <div>
                    <p className="text-sm font-medium text-secondary-900">{item.productName}</p>
                    <p className="text-xs text-secondary-500">
                      {item.productSku}
                      {' · '}
                      {item.unitName}
                      {' · '}
                      {t('cart.currentStock', { count: item.currentStock })}
                    </p>
                  </div>
                </td>
                <td className="px-4 py-3">
                  <input
                    type="number"
                    min={MIN_OPERATIONAL_QUANTITY}
                    step="any"
                    className="input w-24"
                    value={quantityDrafts[item.key] ?? String(item.quantity)}
                    aria-label={t('cart.quantityFor', { name: item.productName })}
                    onChange={event => {
                      const raw = event.target.value;
                      setQuantityDrafts(previous => ({ ...previous, [item.key]: raw }));
                      const parsed = Number(raw);
                      if (
                        raw !== '' &&
                        Number.isFinite(parsed) &&
                        parsed >= MIN_OPERATIONAL_QUANTITY
                      ) {
                        onQuantityChange(item.key, parsed);
                      }
                    }}
                    onBlur={() => {
                      const raw = quantityDrafts[item.key];
                      clearQuantityDraft(item.key);
                      if (raw === undefined || raw === '') return;
                      const parsed = Number(raw);
                      if (!Number.isFinite(parsed)) return;
                      onQuantityChange(item.key, Math.max(MIN_OPERATIONAL_QUANTITY, parsed));
                    }}
                  />
                </td>
                <td className="px-4 py-3">
                  <input
                    type="number"
                    min={0}
                    step="0.01"
                    className="input w-32"
                    value={item.costPerUnit}
                    aria-label={t('cart.costFor', { name: item.productName })}
                    onChange={event =>
                      onCostChange(item.key, Math.max(0, Number(event.target.value) || 0))
                    }
                  />
                </td>
                <td className="px-4 py-3 text-sm text-secondary-700">
                  {getOrderNormalizedQuantity(item)}
                </td>
                <td className="px-4 py-3 text-sm font-medium text-secondary-900">
                  {formatCurrency(getOrderLineTotal(item))}
                </td>
                <td className="px-4 py-3 text-right">
                  <button
                    className="btn-ghost btn-icon h-8 w-8 text-danger-500 hover:text-danger-700"
                    onClick={() => onRemove(item.key)}
                    aria-label={t('cart.removeItem', { name: item.productName })}
                  >
                    <Trash2 className="h-4 w-4" />
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
