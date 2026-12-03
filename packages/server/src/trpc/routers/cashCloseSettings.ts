/**
 * Tenant-level cash-close settings router.
 *
 * Reads + writes `tenants.settings.cashClose`. Current shape carries a
 * single field (`blindClose`); the namespace is intentionally a nested
 * object so future close-flow settings (recount policy, discrepancy
 * thresholds) can land here without re-shaping the client.
 *
 * - `.get` — managerOrAdmin (serves the admin settings card; the POS
 * modal reads the value from the `auth.me` session payload instead).
 * - `.update` — admin-only. Writes the partial patch back via
 * `writeCashCloseSettingsSync` in one transaction with its audit row.
 *
 * @module trpc/routers/cashCloseSettings
 */
import { z } from 'zod';

import { router } from '../init.js';
import { adminProcedure, managerOrAdminProcedure } from '../middleware/roles.js';
import { isValidCashRoundingStep, roundMoney } from '../../lib/money.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import {
  DEFAULT_CASH_CLOSE_SETTINGS,
  resolveCashCloseSettings,
  writeCashCloseSettingsSync,
  type PaymentFeeRates,
} from '../../services/cash-close-settings.js';

const feeRateSchema = z
  .number()
  .finite()
  .min(0)
  .max(100)
  .refine(value => roundMoney(value) === value, 'Commission rate supports up to 2 decimal places');

const paymentFeeRatesInput = z
  .object({
    cash: feeRateSchema.optional(),
    card: feeRateSchema.optional(),
    transfer: feeRateSchema.optional(),
    credit: feeRateSchema.optional(),
    loyalty: feeRateSchema.optional(),
    store_credit: feeRateSchema.optional(),
    other: feeRateSchema.optional(),
  })
  .strict();

export const updateCashCloseSettingsInput = z.object({
  blindClose: z.boolean().optional(),
  cashRoundingStep: z
    .number()
    .int()
    .refine(value => isValidCashRoundingStep(value), 'Unsupported cash rounding step')
    .nullable()
    .optional(),
  allowManagersProfitInDayClose: z.boolean().optional(),
  paymentFeeRates: paymentFeeRatesInput.optional(),
});

export const cashCloseSettingsRouter = router({
  get: managerOrAdminProcedure.query(async ({ ctx }) => {
    const settings = await resolveCashCloseSettings(ctx.db, ctx.tenantId);
    return {
      blindClose: settings.blindClose,
      cashRoundingStep: settings.cashRoundingStep,
      allowManagersProfitInDayClose: settings.allowManagersProfitInDayClose,
      paymentFeeRates: settings.paymentFeeRates,
      defaults: DEFAULT_CASH_CLOSE_SETTINGS,
    };
  }),

  update: adminProcedure.input(updateCashCloseSettingsInput).mutation(async ({ ctx, input }) => {
    const patch = {
      ...(input.blindClose !== undefined ? { blindClose: input.blindClose } : {}),
      ...(input.cashRoundingStep !== undefined ? { cashRoundingStep: input.cashRoundingStep } : {}),
      ...(input.allowManagersProfitInDayClose !== undefined
        ? { allowManagersProfitInDayClose: input.allowManagersProfitInDayClose }
        : {}),
      ...(input.paymentFeeRates !== undefined
        ? { paymentFeeRates: input.paymentFeeRates as PaymentFeeRates }
        : {}),
    };
    const settings = ctx.db.transaction(tx => {
      const { before, after, changed } = writeCashCloseSettingsSync(tx, ctx.tenantId, patch);
      if (changed) {
        writeAuditLog({
          tx,
          tenantId: ctx.tenantId,
          actorId: ctx.user!.id,
          action: 'cash_close.settings.update',
          resourceType: 'tenant',
          resourceId: ctx.tenantId,
          before: { ...before },
          after: { ...after },
        });
      }
      return after;
    });
    return {
      blindClose: settings.blindClose,
      cashRoundingStep: settings.cashRoundingStep,
      allowManagersProfitInDayClose: settings.allowManagersProfitInDayClose,
      paymentFeeRates: settings.paymentFeeRates,
    };
  }),
});

export type CashCloseSettingsRouter = typeof cashCloseSettingsRouter;
