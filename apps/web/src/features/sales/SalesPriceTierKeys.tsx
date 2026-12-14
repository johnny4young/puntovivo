import { useTranslation } from 'react-i18next';

interface SalesPriceTierKeysProps {
  tier: 1 | 2 | 3;
  onChange: (tier: 1 | 2 | 3) => void;
}

/** P1 / P2 / P3 for the active ticket. */
export function SalesPriceTierKeys({ tier: current, onChange }: SalesPriceTierKeysProps) {
  const { t } = useTranslation('sales');
  return (
    <div
      className="flex shrink-0 items-center gap-0.5 rounded-xl border border-line bg-surface-3 p-0.5"
      role="group"
      aria-label={t('checkout.priceTier.groupLabel')}
      data-testid="sales-price-tier"
    >
      {([1, 2, 3] as const).map(tier => (
        <button
          key={tier}
          type="button"
          className="sales-tier-key"
          aria-pressed={tier === current}
          data-testid={`sales-price-tier-${tier}`}
          title={t(`checkout.priceTier.tier${tier}Title`)}
          onClick={() => onChange(tier)}
        >
          {t(`checkout.priceTier.tier${tier}`)}
        </button>
      ))}
    </div>
  );
}
