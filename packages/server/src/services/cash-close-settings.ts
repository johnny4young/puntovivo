/**
 * Per-tenant cash-close settings.
 *
 * Mirrors the restaurant-settings pattern (`services/restaurant/settings.ts`):
 * defensive read of `tenants.settings.cashClose.*`, merge with the
 * `DEFAULT_CASH_CLOSE_SETTINGS` baseline, persist via a partial patch.
 *
 * Today the only field is `blindClose`. `true` (the default) keeps the
 * anti-fraud blind close: cashiers count the till without seeing the
 * expected balance, and only managers/admins get the live over/short
 * semaphore (). `false` is an explicit tenant opt-out — e.g. an
 * owner-operated shop — that shows the live semaphore to every role.
 *
 * The value reaches the POS through the `auth.me` session payload (the
 * tenant row's `settings` blob is passed verbatim), so like the restaurant
 * service-charge rate, a change here is picked up on the next login or
 * page refresh.
 *
 * @module services/cash-close-settings
 */

import { eq } from 'drizzle-orm';

import type { DatabaseInstance } from '../db/index.js';
import { paymentMethodEnum, tenants } from '../db/schema.js';
import { isValidCashRoundingStep, roundMoney } from '../lib/money.js';
import { readTenantSettingsRow } from './tenant-settings-read.js';

export type PaymentMethodFeeKey = (typeof paymentMethodEnum)[number];
export type PaymentFeeRates = Partial<Record<PaymentMethodFeeKey, number>>;

/** Tenant-level knobs for the cash-session close and profitability policy. */
export interface CashCloseSettings {
  /**
   * When true (default), the close is blind for cashiers: the expected
   * balance stays hidden while they count and only managers/admins see
   * the live over/short semaphore. When false, every role sees it.
   */
  blindClose: boolean;
  /**
   * Optional smallest-coin step (e.g. 50 for COP, 10 for CLP) applied only to
   * single-tender cash sales and pure cash refunds. Card, transfer and split
   * tenders remain on the currency's base payable unit.
   */
  cashRoundingStep: number | null;
  /**
   * When true, managers can see the profitability-by-payment-method card on
   * Day Close alongside admins. Defaults to false (owner/admin-only).
   */
  allowManagersProfitInDayClose: boolean;
  /**
   * Per-payment-method processing commission rate (percentage 0–100, 2 decimals)
   * frozen onto new `sale_payments` rows at checkout.
   */
  paymentFeeRates: PaymentFeeRates;
}

export const DEFAULT_CASH_CLOSE_SETTINGS: CashCloseSettings = {
  blindClose: true,
  cashRoundingStep: null,
  allowManagersProfitInDayClose: false,
  paymentFeeRates: {},
};

function normalizeBlindClose(raw: unknown): boolean {
  return typeof raw === 'boolean' ? raw : DEFAULT_CASH_CLOSE_SETTINGS.blindClose;
}

function normalizeCashRoundingStep(raw: unknown): number | null {
  return isValidCashRoundingStep(raw) ? raw : null;
}

function normalizeAllowManagersProfit(raw: unknown): boolean {
  return typeof raw === 'boolean' ? raw : DEFAULT_CASH_CLOSE_SETTINGS.allowManagersProfitInDayClose;
}

export function normalizePaymentFeeRates(raw: unknown): PaymentFeeRates {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return {};
  const record = raw as Record<string, unknown>;
  const normalized: PaymentFeeRates = {};
  for (const method of paymentMethodEnum) {
    const value = record[method];
    if (typeof value !== 'number' || !Number.isFinite(value)) continue;
    const rounded = roundMoney(value);
    if (rounded > 0 && rounded <= 100) {
      normalized[method] = rounded;
    }
  }
  return normalized;
}

export function computePaymentFee(
  amount: number,
  method: PaymentMethodFeeKey,
  feeRates: PaymentFeeRates
): { feeRatePct: number; feeAmount: number } {
  const rate = feeRates[method] ?? 0;
  if (rate <= 0 || amount <= 0) return { feeRatePct: 0, feeAmount: 0 };
  const feeRatePct = roundMoney(rate);
  const feeAmount = roundMoney((amount * feeRatePct) / 100);
  return { feeRatePct, feeAmount };
}

function paymentFeeRatesEqual(a: PaymentFeeRates, b: PaymentFeeRates): boolean {
  return paymentMethodEnum.every(method => (a[method] ?? 0) === (b[method] ?? 0));
}

/** Synchronous reader for callers inside a Drizzle SQLite write transaction. */
export function resolveCashCloseSettingsSync(
  db: DatabaseInstance,
  tenantId: string
): CashCloseSettings {
  const tenant = readTenantSettingsRow(db, tenantId);
  const blob = (tenant?.settings ?? {}) as Record<string, unknown>;
  const cashClose = (blob.cashClose ?? {}) as Partial<CashCloseSettings>;
  return {
    blindClose: normalizeBlindClose(cashClose.blindClose),
    cashRoundingStep: normalizeCashRoundingStep(cashClose.cashRoundingStep),
    allowManagersProfitInDayClose: normalizeAllowManagersProfit(
      cashClose.allowManagersProfitInDayClose
    ),
    paymentFeeRates: normalizePaymentFeeRates(cashClose.paymentFeeRates),
  };
}

/**
 * Read `tenants.settings.cashClose` for a tenant, merging with the
 * defaults so callers can treat the return value as total.
 */
export async function resolveCashCloseSettings(
  db: DatabaseInstance,
  tenantId: string
): Promise<CashCloseSettings> {
  return resolveCashCloseSettingsSync(db, tenantId);
}

/**
 * Persist (a partial patch of) `tenants.settings.cashClose` with synchronous
 * calls, so a router can write it and its audit row in one transaction.
 */
export function writeCashCloseSettingsSync(
  db: DatabaseInstance,
  tenantId: string,
  patch: Partial<CashCloseSettings>
): { before: CashCloseSettings; after: CashCloseSettings; changed: boolean } {
  const tenant = db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  const settings = (tenant?.settings ?? {}) as Record<string, unknown>;
  const stored = (settings.cashClose ?? {}) as Partial<CashCloseSettings>;
  const before: CashCloseSettings = {
    blindClose: normalizeBlindClose(stored.blindClose),
    cashRoundingStep: normalizeCashRoundingStep(stored.cashRoundingStep),
    allowManagersProfitInDayClose: normalizeAllowManagersProfit(
      stored.allowManagersProfitInDayClose
    ),
    paymentFeeRates: normalizePaymentFeeRates(stored.paymentFeeRates),
  };
  if (
    patch.blindClose === undefined &&
    patch.cashRoundingStep === undefined &&
    patch.allowManagersProfitInDayClose === undefined &&
    patch.paymentFeeRates === undefined
  ) {
    return { before, after: before, changed: false };
  }
  const after: CashCloseSettings = {
    blindClose:
      patch.blindClose === undefined ? before.blindClose : normalizeBlindClose(patch.blindClose),
    cashRoundingStep:
      patch.cashRoundingStep === undefined
        ? before.cashRoundingStep
        : normalizeCashRoundingStep(patch.cashRoundingStep),
    allowManagersProfitInDayClose:
      patch.allowManagersProfitInDayClose === undefined
        ? before.allowManagersProfitInDayClose
        : normalizeAllowManagersProfit(patch.allowManagersProfitInDayClose),
    paymentFeeRates:
      patch.paymentFeeRates === undefined
        ? before.paymentFeeRates
        : normalizePaymentFeeRates({ ...before.paymentFeeRates, ...patch.paymentFeeRates }),
  };
  const changed =
    before.blindClose !== after.blindClose ||
    before.cashRoundingStep !== after.cashRoundingStep ||
    before.allowManagersProfitInDayClose !== after.allowManagersProfitInDayClose ||
    !paymentFeeRatesEqual(before.paymentFeeRates, after.paymentFeeRates);
  if (!changed) return { before, after: before, changed: false };
  settings.cashClose = after;
  db.update(tenants)
    .set({ settings, updatedAt: new Date().toISOString() })
    .where(eq(tenants.id, tenantId))
    .run();
  return { before, after, changed: true };
}

/** Async wrapper for callers outside a transaction. Returns the merged settings. */
export async function writeCashCloseSettings(
  db: DatabaseInstance,
  tenantId: string,
  patch: Partial<CashCloseSettings>
): Promise<CashCloseSettings> {
  return writeCashCloseSettingsSync(db, tenantId, patch).after;
}
