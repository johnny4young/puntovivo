/**
 * Authentication Middleware
 *
 * Ensures user is authenticated before accessing protected procedures
 */

import { TRPCError } from '@trpc/server';
import { and, eq } from 'drizzle-orm';
import { evaluatePasswordExpiration } from '@puntovivo/shared/password-policy';
import { middleware, publicProcedure } from '../init.js';
import { users } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import {
  readPasswordChangedAtSync,
  readTenantPasswordExpirationSync,
} from '../../services/password-policy.js';

/** Procedures that must remain reachable while a user's password is expired. */
const PASSWORD_EXPIRED_EXEMPT_PATHS = new Set([
  'auth.me',
  'auth.changePassword',
  'auth.logout',
  'auth.registerDevice',
  'auth.refresh',
  'passwordPolicy.get',
]);

const isAuthenticated = middleware(async ({ ctx, path, next }) => {
  if (!ctx.user) {
    throw new TRPCError({
      code: 'UNAUTHORIZED',
      message: 'You must be logged in to perform this action',
    });
  }

  // Staff who switched in by PIN never type their account password at the till.
  if (
    ctx.user.authMethod !== 'staff_pin' &&
    !PASSWORD_EXPIRED_EXEMPT_PATHS.has(path) &&
    typeof ctx.db?.select === 'function'
  ) {
    const { expirationDays, startedAt } = readTenantPasswordExpirationSync(
      ctx.db,
      ctx.user.tenantId
    );
    if (expirationDays !== null) {
      const account = ctx.db
        .select({ createdAt: users.createdAt })
        .from(users)
        .where(and(eq(users.id, ctx.user.id), eq(users.tenantId, ctx.user.tenantId)))
        .get();
      if (account) {
        const passwordChangedAt = readPasswordChangedAtSync(ctx.db, ctx.user.id, ctx.user.tenantId);
        if (
          evaluatePasswordExpiration({
            passwordChangedAt,
            createdAt: account.createdAt,
            expirationStartedAt: startedAt,
            expirationDays,
          }).expired
        ) {
          throwServerError({
            trpcCode: 'FORBIDDEN',
            errorCode: 'AUTH_PASSWORD_EXPIRED',
            message: 'Your password has expired and must be changed before continuing',
          });
        }
      }
    }
  }

  return next({
    ctx: {
      ...ctx,
      user: ctx.user, // Now TypeScript knows user is not null
    },
  });
});

export const protectedProcedure = publicProcedure.use(isAuthenticated);
