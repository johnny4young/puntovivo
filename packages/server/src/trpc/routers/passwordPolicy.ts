/**
 * Tenant-level password policy router.
 *
 * Reads and writes `tenants.settings.passwordPolicy`.
 * - `.get` — any authenticated tenant user (used by password forms & admin editor).
 * - `.update` — admin-only, audited atomically in `audit_logs`.
 *
 * @module trpc/routers/passwordPolicy
 */
import { z } from 'zod';
import {
  DEFAULT_PASSWORD_POLICY,
  PASSWORD_EXPIRATION_MAX_DAYS,
  PASSWORD_EXPIRATION_MIN_DAYS,
  PASSWORD_MIN_LENGTH_CEILING,
  PASSWORD_MIN_LENGTH_FLOOR,
} from '@puntovivo/shared/password-policy';

import { router } from '../init.js';
import { adminProcedure } from '../middleware/roles.js';
import { tenantProcedure } from '../middleware/tenant.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import {
  resolvePasswordPolicySync,
  writePasswordPolicySync,
} from '../../services/password-policy.js';

export const updatePasswordPolicyInput = z
  .object({
    minLength: z
      .number()
      .int()
      .min(PASSWORD_MIN_LENGTH_FLOOR)
      .max(PASSWORD_MIN_LENGTH_CEILING)
      .optional(),
    requireUppercase: z.boolean().optional(),
    requireLowercase: z.boolean().optional(),
    requireNumber: z.boolean().optional(),
    requireSpecialChar: z.boolean().optional(),
    expirationDays: z
      .number()
      .int()
      .min(PASSWORD_EXPIRATION_MIN_DAYS)
      .max(PASSWORD_EXPIRATION_MAX_DAYS)
      .nullable()
      .optional(),
    requireChangeAfterAdminSet: z.boolean().optional(),
  })
  .strict();

export const passwordPolicyRouter = router({
  get: tenantProcedure.query(({ ctx }) => {
    const policy = resolvePasswordPolicySync(ctx.db, ctx.tenantId);
    return {
      ...policy,
      defaults: DEFAULT_PASSWORD_POLICY,
    };
  }),

  update: adminProcedure.input(updatePasswordPolicyInput).mutation(({ ctx, input }) => {
    const patch = {
      ...(input.minLength !== undefined ? { minLength: input.minLength } : {}),
      ...(input.requireUppercase !== undefined ? { requireUppercase: input.requireUppercase } : {}),
      ...(input.requireLowercase !== undefined ? { requireLowercase: input.requireLowercase } : {}),
      ...(input.requireNumber !== undefined ? { requireNumber: input.requireNumber } : {}),
      ...(input.requireSpecialChar !== undefined
        ? { requireSpecialChar: input.requireSpecialChar }
        : {}),
      ...(input.expirationDays !== undefined ? { expirationDays: input.expirationDays } : {}),
      ...(input.requireChangeAfterAdminSet !== undefined
        ? { requireChangeAfterAdminSet: input.requireChangeAfterAdminSet }
        : {}),
    };
    const policy = ctx.db.transaction(tx => {
      const { before, after, changed } = writePasswordPolicySync(tx, ctx.tenantId, patch);
      if (changed) {
        writeAuditLog({
          tx,
          tenantId: ctx.tenantId,
          actorId: ctx.user!.id,
          action: 'password_policy.update',
          resourceType: 'tenant',
          resourceId: ctx.tenantId,
          before: { ...before },
          after: { ...after },
        });
      }
      return after;
    });
    return policy;
  }),
});

export type PasswordPolicyRouter = typeof passwordPolicyRouter;
