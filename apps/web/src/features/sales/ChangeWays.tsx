import { useTranslation } from 'react-i18next';
import { formatCurrency } from '@/lib/utils';
import { changeBreakdown } from './cashDenominations';

/** One way to hand the change over, in bills and coins; nothing for currencies without a known cash set. */
export function ChangeWays({ change, currencyCode }: { change: number; currencyCode: string }) {
  const { t } = useTranslation('sales');
  const breakdown = changeBreakdown(change, currencyCode);
  if (!breakdown) return null;

  return (
    <div className="sale-pay-change-ways" data-testid="payment-change-breakdown">
      <span>{t('payment.changeWay')}</span>
      <ul className="sale-pay-change-list">
        {breakdown.bills.map(({ value, count }) => (
          <li key={value} className="sale-pay-change-chip">
            {t('payment.changeBill', { quantity: count, amount: formatCurrency(value) })}
          </li>
        ))}
        {breakdown.coins > 0 && (
          <li className="sale-pay-change-chip">
            {t('payment.changeCoins', { amount: formatCurrency(breakdown.coins) })}
          </li>
        )}
      </ul>
    </div>
  );
}
