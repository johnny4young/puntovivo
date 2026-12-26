/** client-only, aggregate-only daily pulse image and share helpers. */
export { createDayClosePulsePng } from './dayClosePulseImage';

export interface DayClosePulseCardModel {
  brand: string;
  title: string;
  date: string;
  salesLabel: string;
  salesValue: string;
  salesDetail: string;
  marginLabel: string;
  marginValue: string;
  marginDetail: string;
  averageTicketLabel: string;
  averageTicketValue: string;
  comparisonLabel: string;
  comparisonValue: string;
  privacyNote: string;
}

export type PulseComparisonDirection = 'up' | 'down' | 'flat' | 'unavailable';

export function pulseComparisonDirection(value: number | null): PulseComparisonDirection {
  if (value === null) return 'unavailable';
  if (value > 0) return 'up';
  if (value < 0) return 'down';
  return 'flat';
}

/** The model intentionally has no customer, cashier, register, or product
 * fields, keeping both the text and generated image free from customer PII. */
export function buildDayClosePulseText(model: DayClosePulseCardModel): string {
  return [
    `${model.title} · ${model.date}`,
    `${model.salesLabel}: ${model.salesValue} (${model.salesDetail})`,
    `${model.marginLabel}: ${model.marginValue} (${model.marginDetail})`,
    `${model.averageTicketLabel}: ${model.averageTicketValue}`,
    `${model.comparisonLabel}: ${model.comparisonValue}`,
    '',
    model.brand,
  ].join('\n');
}

export function buildDayCloseWhatsAppUrl(model: DayClosePulseCardModel): string {
  return `https://wa.me/?text=${encodeURIComponent(buildDayClosePulseText(model))}`;
}
