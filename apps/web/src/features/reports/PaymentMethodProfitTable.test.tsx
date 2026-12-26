import { describe, expect, it } from 'vitest';
import { render, screen } from '@/test/utils';
import i18n from '@/i18n';
import {
  PaymentMethodProfitTable,
  type PaymentChannelProfitRow,
  type PaymentMethodProfitRow,
  type PaymentMethodProfitSummary,
} from './PaymentMethodProfitTable';

describe('PaymentMethodProfitTable', () => {
  it('muestra — y Sin costo en filas, subcanales y total cuando ventas y devoluciones sin costo se compensan en cero', async () => {
    await i18n.changeLanguage('es');

    const rows: PaymentMethodProfitRow[] = [
      {
        method: 'cash',
        salesCount: 1,
        revenue: 0,
        costedRevenue: 0,
        uncostedRevenue: 0,
        uncostedLineCount: 2,
        cogs: 0,
        grossProfit: 0,
        grossMarginPct: 0,
        fees: 0,
        costedFees: 0,
        netProfit: 0,
        netMarginPct: 0,
      },
      {
        method: 'transfer',
        salesCount: 1,
        revenue: 0,
        costedRevenue: 0,
        uncostedRevenue: 0,
        uncostedLineCount: 2,
        cogs: 0,
        grossProfit: 0,
        grossMarginPct: 0,
        fees: 0,
        costedFees: 0,
        netProfit: 0,
        netMarginPct: 0,
      },
    ];
    const channels: PaymentChannelProfitRow[] = [
      {
        channelKey: 'transfer:dest:nequi',
        method: 'transfer',
        channelLabel: 'Nequi',
        transferDestinationId: 'dest-nequi',
        salesCount: 1,
        revenue: 0,
        costedRevenue: 0,
        uncostedRevenue: 0,
        uncostedLineCount: 2,
        cogs: 0,
        grossProfit: 0,
        grossMarginPct: 0,
        fees: 0,
        costedFees: 0,
        netProfit: 0,
        netMarginPct: 0,
      },
    ];
    const summary: PaymentMethodProfitSummary = {
      revenue: 0,
      costedRevenue: 0,
      uncostedRevenue: 0,
      uncostedLineCount: 2,
      cogs: 0,
      grossProfit: 0,
      grossMarginPct: 0,
      fees: 0,
      costedFees: 0,
      netProfit: 0,
      netMarginPct: 0,
    };

    const view = render(
      <PaymentMethodProfitTable rows={rows} channels={channels} summary={summary} />
    );

    for (const testId of [
      'payment-method-row-cash',
      'payment-method-row-transfer',
      'payment-channel-row-transfer:dest:nequi',
    ]) {
      const row = screen.getByTestId(testId);
      expect(row).toHaveTextContent('—');
      expect(row).toHaveTextContent('Sin costo');
      expect(row).not.toHaveTextContent(/0[.,]0\s*%/);
    }

    const footerRow = view.container.querySelector('tfoot tr');
    expect(footerRow).not.toBeNull();
    expect(footerRow).toHaveTextContent('—');
    expect(footerRow).toHaveTextContent('Sin costo');
    expect(footerRow).not.toHaveTextContent(/0[.,]0\s*%/);

    view.unmount();
    await i18n.changeLanguage('en');
  });
});
