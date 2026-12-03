import type { ShoppingBag } from 'lucide-react';
import { METRIC_CLASS } from './dayCloseReportFormat';

export function Metric({
  label,
  value,
  detail,
  testId,
}: {
  label: string;
  value: string;
  detail?: string;
  testId?: string;
}) {
  return (
    <div className={METRIC_CLASS} data-testid={testId}>
      <p className="text-[11px] font-semibold uppercase tracking-[0.14em] text-secondary-500">
        {label}
      </p>
      <p className="mt-1.5 font-display text-xl tabular-nums text-secondary-950">{value}</p>
      {detail && <p className="mt-1 text-xs text-secondary-500">{detail}</p>}
    </div>
  );
}
export function SectionTitle({ icon: Icon, title }: { icon: typeof ShoppingBag; title: string }) {
  return (
    <h2 className="flex items-center gap-2 text-base font-semibold text-secondary-950">
      <Icon className="h-4 w-4 text-primary-600" aria-hidden="true" />
      {title}
    </h2>
  );
}
