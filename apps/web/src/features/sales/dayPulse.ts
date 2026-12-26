import type { TFunction } from 'i18next';
import { formatCurrency } from '@/lib/utils';

/**
 * The fields the shareable day pulse consumes. A local
 * structural type (instead of the router inference) so the pure builder
 * stays unit-testable without a tRPC harness; it matches the
 * `cashSessions.dayCloseSummary` payload by construction.
 */
export interface DayPulseSummary {
  session: { registerName: string };
  day: { date: string; salesCount: number; revenue: number };
  previousWeek: { revenue: number } | null;
  margin: {
    grossProfit: number | null;
    grossMarginPct: number | null;
    uncostedRevenue?: number;
  } | null;
  streakDays: number;
}

export function formatDayCloseMarginNote(
  uncostedRevenue: number | undefined,
  t: TFunction
): string {
  return uncostedRevenue
    ? ` · ${t('sales:cashSession.dayClose.marginUncostedNote', {
        amount: formatCurrency(Math.abs(uncostedRevenue)),
      })}`
    : '';
}

/**
 * Build the WhatsApp-ready day pulse. Plain text on purpose (v1 of ):
 * every line is aggregate business data — sales, average ticket, optional
 * margin (only present when the server sent it, i.e. owner roles), the
 * same-weekday-last-week delta, and the balanced streak. NO customer data
 * ever enters this string.
 */
export function buildDayPulseText(summary: DayPulseSummary, t: TFunction): string {
  const lines: string[] = [];
  lines.push(
    t('sales:cashSession.dayClose.pulse.title', {
      date: summary.day.date,
      registerName: summary.session.registerName,
    })
  );
  lines.push(
    t('sales:cashSession.dayClose.pulse.sales', {
      amount: formatCurrency(summary.day.revenue),
      count: summary.day.salesCount,
    })
  );
  if (summary.day.salesCount > 0) {
    lines.push(
      t('sales:cashSession.dayClose.pulse.avgTicket', {
        amount: formatCurrency(summary.day.revenue / summary.day.salesCount),
      })
    );
  }
  if (summary.margin) {
    if (summary.margin.grossMarginPct === null || summary.margin.grossProfit === null) {
      lines.push(t('sales:cashSession.dayClose.pulse.marginNoCost'));
    } else {
      lines.push(
        t('sales:cashSession.dayClose.pulse.margin', {
          amount: formatCurrency(summary.margin.grossProfit),
          percent: summary.margin.grossMarginPct.toFixed(1),
        })
      );
      if ((summary.margin.uncostedRevenue ?? 0) !== 0) {
        lines.push(
          t('sales:cashSession.dayClose.pulse.marginUncostedNote', {
            amount: formatCurrency(Math.abs(summary.margin.uncostedRevenue ?? 0)),
          })
        );
      }
    }
  }
  if (summary.previousWeek && summary.previousWeek.revenue > 0) {
    const deltaPct = Math.round(
      ((summary.day.revenue - summary.previousWeek.revenue) / summary.previousWeek.revenue) * 100
    );
    const key =
      deltaPct > 0
        ? 'pulse.vsLastWeekUp'
        : deltaPct < 0
          ? 'pulse.vsLastWeekDown'
          : 'pulse.vsLastWeekFlat';
    lines.push(t(`sales:cashSession.dayClose.${key}`, { percent: Math.abs(deltaPct) }));
  }
  if (summary.streakDays > 0) {
    lines.push(t('sales:cashSession.dayClose.pulse.streak', { count: summary.streakDays }));
  }
  return lines.join('\n');
}

/** wa.me deep link for the pulse (v1 share channel per the spec). */
export function buildWhatsAppShareUrl(text: string): string {
  return `https://wa.me/?text=${encodeURIComponent(text)}`;
}
