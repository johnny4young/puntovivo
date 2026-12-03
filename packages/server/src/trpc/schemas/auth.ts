/**
 * Auth Zod Schemas
 *
 * Input/output validation schemas for auth tRPC procedures
 *
 * @module trpc/schemas/auth
 */

import { z } from 'zod';
import {
  DEFAULT_PASSWORD_POLICY,
  PASSWORD_MAX_LENGTH,
  PASSWORD_MIN_LENGTH_FLOOR,
  type PasswordPolicy,
} from '@puntovivo/shared/password-policy';
import { emailField } from './common.js';
import { STAFF_PIN_PATTERN } from '../../security/staffPins.js';
import { validatePasswordAgainstPolicy } from '../../services/password-policy.js';

// ============================================================================
// Input Schemas
// ============================================================================

export const loginInput = z
  .object({
    // login historically accepts `admin@localhost` (no TLD) for the
    // seeded admin account. Normalise to lowercase + trim but skip the
    // strict `.email()` regex so a legacy install can still authenticate.
    email: emailField('Invalid email address', { strict: false }),
    password: z.string().min(1, 'Password is required'),
  })
  .strict();

/**
 * Baseline password input bounds (4–128 chars). Tenant-specific complexity
 * rules are enforced inside each procedure using `resolvePasswordPolicySync`.
 */
export const passwordInputSchema = z
  .string()
  .min(
    PASSWORD_MIN_LENGTH_FLOOR,
    `Password must be at least ${PASSWORD_MIN_LENGTH_FLOOR} characters`
  )
  .max(PASSWORD_MAX_LENGTH, `Password must be at most ${PASSWORD_MAX_LENGTH} characters`);

export const strongPasswordSchema = passwordInputSchema;

export const changePasswordInput = z
  .object({
    currentPassword: z.string().min(1, 'Current password is required'),
    newPassword: passwordInputSchema,
  })
  .strict();

export const generateRecoveryCodeInput = z
  .object({
    currentPassword: z.string().min(1, 'Current password is required'),
  })
  .strict();

export const recoverWithCodeInput = z
  .object({
    email: emailField('Invalid email address', { strict: false }),
    recoveryCode: z.string().trim().min(1, 'Recovery code is required').max(64),
    newPassword: passwordInputSchema,
  })
  .strict();

export const localOwnerRecoveryInput = z
  .object({
    email: emailField('Invalid email address', { strict: false }),
    newPassword: passwordInputSchema,
  })
  .strict();

export const staffPinSchema = z
  .string()
  .regex(STAFF_PIN_PATTERN, 'Staff PIN must contain exactly 6 digits');

export const switchStaffInput = z
  .object({
    targetUserId: z.string().min(1, 'Target user is required'),
    pin: staffPinSchema,
  })
  .strict();

// ============================================================================
// Output Schemas
// ============================================================================

export const authUserOutput = z.object({
  id: z.string(),
  email: z.string(),
  name: z.string(),
  role: z.string(),
  tenantId: z.string(),
});

export const authTenantOutput = z.object({
  id: z.string(),
  name: z.string(),
  slug: z.string(),
});

export const loginOutput = z.object({
  token: z.string(),
  user: authUserOutput,
  tenant: authTenantOutput,
});

export const meOutput = z.object({
  user: z.object({
    id: z.string(),
    email: z.string(),
    name: z.string(),
    role: z.string(),
    tenantId: z.string(),
    isActive: z.boolean().nullable(),
    createdAt: z.string(),
  }),
  tenant: z
    .object({
      id: z.string(),
      name: z.string(),
      slug: z.string(),
      settings: z.record(z.string(), z.unknown()).nullable(),
    })
    .nullable(),
});

export const refreshOutput = z.object({
  token: z.string(),
});

export const successOutput = z.object({
  success: z.boolean(),
  message: z.string(),
});

// ============================================================================
// Password Validation
// ============================================================================

/**
 * Validate password strength against the supplied tenant policy
 * (defaults to the flexible baseline policy).
 */
export function validatePasswordStrength(
  password: string,
  policy: PasswordPolicy = DEFAULT_PASSWORD_POLICY
): {
  valid: boolean;
  errors: string[];
} {
  const { valid, errors } = validatePasswordAgainstPolicy(password, policy);
  return { valid, errors };
}
