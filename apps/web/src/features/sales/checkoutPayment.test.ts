import { describe, expect, it } from 'vitest';
import type { SalePaymentValues } from '@/features/sales/SalePaymentModal';
import type { SalePayment } from '@/types';
import {
  checkoutUsesCreditTender,
  getCheckoutPaymentState,
  getRequestedPaymentStatus,
  paymentsNeedBreakdown,
  resolveCheckoutPayableTotal,
} from './checkoutPayment';

function buildPaymentValues(overrides?: Partial<SalePaymentValues>): SalePaymentValues {
  return {
    customerId: '',
    paymentMethod: 'cash',
    amountReceived: 100,
    notes: '',
    tenders: [],
    tipAmount: 0,
    tipMethod: null,
    serviceChargeAmount: 0,
    serviceChargeRate: null,
    creditOverride: false,
    ...overrides,
  };
}

describe('checkoutPayment', () => {
  it('rounds the grand total to the payable unit before deriving the tender payload', () => {
    const values = buildPaymentValues({
      tenders: [{ method: 'card', amount: 10001, reference: '' }],
    });

    const payable = resolveCheckoutPayableTotal(values, 10000.6, 'COP', 50);
    expect(payable).toBe(10001);
    expect(getCheckoutPaymentState(values, payable).amountReceived).toBe(10001);
  });

  it('applies the coin step only when every tender is cash', () => {
    const cashOnly = buildPaymentValues({
      tenders: [{ method: 'cash', amount: 10000, reference: '' }],
    });
    const mixed = buildPaymentValues({
      tenders: [
        { method: 'cash', amount: 5000, reference: '' },
        { method: 'card', amount: 5020, reference: '' },
      ],
    });

    expect(resolveCheckoutPayableTotal(cashOnly, 10020, 'COP', 50)).toBe(10000);
    expect(resolveCheckoutPayableTotal(mixed, 10020, 'COP', 50)).toBe(10020);
    expect(resolveCheckoutPayableTotal(buildPaymentValues(), 10020, 'COP', 50)).toBe(10000);
    expect(resolveCheckoutPayableTotal(buildPaymentValues(), 10020, 'COP', null)).toBe(10020);
    expect(resolveCheckoutPayableTotal(buildPaymentValues(), 10.126, 'USD', null)).toBe(10.13);
  });

  it('keeps credit sales pending on the legacy single-tender path', () => {
    const values = buildPaymentValues({
      paymentMethod: 'credit',
      amountReceived: 100,
    });

    expect(getRequestedPaymentStatus(values, 100)).toBe('pending');
    expect(getCheckoutPaymentState(values, 100)).toEqual({
      paymentMethod: 'credit',
      paymentStatus: 'pending',
      amountReceived: 0,
      payments: undefined,
    });
  });

  it('derives a paid checkout state from split tenders even if the hidden legacy method was credit', () => {
    const values = buildPaymentValues({
      paymentMethod: 'credit',
      amountReceived: 0,
      tenders: [
        { method: 'cash', amount: 40, reference: '' },
        { method: 'card', amount: 60, reference: 'AUTH-42' },
      ],
    });

    expect(checkoutUsesCreditTender(values)).toBe(false);
    expect(getRequestedPaymentStatus(values, 100)).toBe('paid');
    expect(getCheckoutPaymentState(values, 100)).toEqual({
      paymentMethod: 'card',
      paymentStatus: 'paid',
      amountReceived: 100,
      payments: [
        { method: 'cash', amount: 40 },
        { method: 'card', amount: 60, reference: 'AUTH-42' },
      ],
    });
  });

  it('derives a partial checkout state from split credit and demotes credit from the dominant legacy method', () => {
    const values = buildPaymentValues({
      paymentMethod: 'cash',
      amountReceived: 0,
      tenders: [
        { method: 'cash', amount: 40, reference: '' },
        { method: 'credit', amount: 60, reference: '' },
      ],
    });

    expect(checkoutUsesCreditTender(values)).toBe(true);
    expect(getRequestedPaymentStatus(values, 100)).toBe('partial');
    expect(getCheckoutPaymentState(values, 100)).toEqual({
      paymentMethod: 'cash',
      paymentStatus: 'partial',
      amountReceived: 100,
      payments: [
        { method: 'cash', amount: 40 },
        { method: 'credit', amount: 60 },
      ],
    });
  });

  describe('paymentsNeedBreakdown', () => {
    function buildPayment(overrides?: Partial<SalePayment>): SalePayment {
      return {
        id: 'pay_1',
        method: 'cash',
        amount: 10,
        reference: null,
        createdAt: '2026-04-17T00:00:00.000Z',
        ...overrides,
      };
    }

    it('returns false when payments is missing or empty', () => {
      expect(paymentsNeedBreakdown(undefined)).toBe(false);
      expect(paymentsNeedBreakdown([])).toBe(false);
    });

    it('returns false for a plain single tender (the Payment tile already covers it)', () => {
      expect(paymentsNeedBreakdown([buildPayment({ reference: '  ' })])).toBe(false);
    });

    it('returns true for a split, a customer-value tender or a referenced tender', () => {
      expect(
        paymentsNeedBreakdown([
          buildPayment({ method: 'cash', amount: 4 }),
          buildPayment({ id: 'pay_2', method: 'card', amount: 6 }),
        ])
      ).toBe(true);
      expect(paymentsNeedBreakdown([buildPayment({ method: 'store_credit' })])).toBe(true);
      expect(
        paymentsNeedBreakdown([buildPayment({ method: 'transfer', reference: 'M482190' })])
      ).toBe(true);
    });
  });

  it('strips blank/whitespace-only references when forwarding split tenders', () => {
    const values = buildPaymentValues({
      tenders: [
        { method: 'cash', amount: 50, reference: '   ' },
        { method: 'transfer', amount: 50, reference: '  WIRE-9   ' },
      ],
    });

    const state = getCheckoutPaymentState(values, 100);

    expect(state.payments).toEqual([
      { method: 'cash', amount: 50 },
      { method: 'transfer', amount: 50, reference: 'WIRE-9' },
    ]);
  });

  it('forwards the QR presentation id on the transfer tender only', () => {
    const values = buildPaymentValues({
      paymentMethod: 'transfer',
      tenders: [
        { method: 'cash', amount: 20, reference: '', presentationId: 'pres-cash' },
        { method: 'card', amount: 20, reference: 'AUTH-1', presentationId: 'pres-card' },
        { method: 'credit', amount: 20, reference: '', presentationId: 'pres-credit' },
        {
          method: 'loyalty',
          amount: 10,
          loyaltyPoints: 2,
          reference: '',
          presentationId: 'pres-loyalty',
        },
        { method: 'transfer', amount: 30, reference: 'WIRE-9', presentationId: 'pres-1' },
      ],
    });

    expect(getCheckoutPaymentState(values, 100).payments).toEqual([
      { method: 'cash', amount: 20 },
      { method: 'card', amount: 20, reference: 'AUTH-1' },
      { method: 'credit', amount: 20 },
      { method: 'loyalty', amount: 10, loyaltyPoints: 2 },
      { method: 'transfer', amount: 30, reference: 'WIRE-9', presentationId: 'pres-1' },
    ]);
  });

  it('forwards whole points only on loyalty tenders', () => {
    const values = buildPaymentValues({
      customerId: 'customer-1',
      tenders: [
        { method: 'loyalty', amount: 20, loyaltyPoints: 4, reference: '' },
        { method: 'store_credit', amount: 30, reference: '' },
        { method: 'cash', amount: 50, loyaltyPoints: undefined, reference: '' },
      ],
    });

    expect(getCheckoutPaymentState(values, 100).payments).toEqual([
      { method: 'loyalty', amount: 20, loyaltyPoints: 4 },
      { method: 'store_credit', amount: 30 },
      { method: 'cash', amount: 50 },
    ]);
  });

  describe('getRequestedPaymentStatus — single-tender branches', () => {
    it('returns "paid" when the cashier covers the total in cash', () => {
      const values = buildPaymentValues({
        paymentMethod: 'cash',
        amountReceived: 120,
      });
      expect(getRequestedPaymentStatus(values, 100)).toBe('paid');
    });

    it('returns "partial" when the cashier covers part of the total', () => {
      const values = buildPaymentValues({
        paymentMethod: 'cash',
        amountReceived: 50,
      });
      expect(getRequestedPaymentStatus(values, 100)).toBe('partial');
    });

    it('returns "pending" when no money has been received and the method is not credit', () => {
      const values = buildPaymentValues({
        paymentMethod: 'cash',
        amountReceived: 0,
      });
      expect(getRequestedPaymentStatus(values, 100)).toBe('pending');
    });

    it('returns "paid" when split tenders exist regardless of the legacy method', () => {
      const values = buildPaymentValues({
        paymentMethod: 'cash',
        amountReceived: 0,
        tenders: [{ method: 'cash', amount: 100, reference: '' }],
      });
      expect(getRequestedPaymentStatus(values, 100)).toBe('paid');
    });

    it('returns "partial" when split tenders include a credit portion', () => {
      const values = buildPaymentValues({
        paymentMethod: 'cash',
        amountReceived: 0,
        tenders: [
          { method: 'cash', amount: 80, reference: '' },
          { method: 'credit', amount: 20, reference: '' },
        ],
      });
      expect(getRequestedPaymentStatus(values, 100)).toBe('partial');
    });
  });

  describe('getCheckoutPaymentState — split-tender dominant-method tie-break', () => {
    it('preserves the first tender on amount ties (cash-biased default)', () => {
      const values = buildPaymentValues({
        tenders: [
          { method: 'cash', amount: 50, reference: '' },
          { method: 'card', amount: 50, reference: '' },
        ],
      });
      // The first tender (cash) wins the tie via strict `>` comparison.
      expect(getCheckoutPaymentState(values, 100).paymentMethod).toBe('cash');
    });

    it('elects the largest tender as the dominant method', () => {
      const values = buildPaymentValues({
        tenders: [
          { method: 'cash', amount: 30, reference: '' },
          { method: 'card', amount: 70, reference: '' },
        ],
      });
      expect(getCheckoutPaymentState(values, 100).paymentMethod).toBe('card');
    });

    it('demotes credit from the dominant method when a non-credit tender exists', () => {
      const values = buildPaymentValues({
        tenders: [
          { method: 'cash', amount: 30, reference: '' },
          { method: 'credit', amount: 70, reference: '' },
        ],
      });
      expect(getCheckoutPaymentState(values, 100).paymentMethod).toBe('cash');
    });

    it('falls back to cash when the tenders array is empty (defensive helper guard)', () => {
      // Synthetic case: tenders=[] forces the legacy branch in the public
      // function. The internal helper never sees this path because the
      // outer `if (values.tenders.length > 0)` short-circuits first.
      const values = buildPaymentValues({
        paymentMethod: 'cash',
        tenders: [],
      });
      expect(getCheckoutPaymentState(values, 100).paymentMethod).toBe('cash');
    });
  });
});
