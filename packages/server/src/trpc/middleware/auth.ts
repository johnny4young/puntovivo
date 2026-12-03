/**
 * Authentication Middleware
 *
 * Ensures user is authenticated before accessing protected procedures
 */

import { TRPCError } from '@trpc/server';
import { and, eq } from 'drizzle-orm';
import { middleware, publicProcedure } from '../init.js';
import { users } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { resolvePasswordChangeStateSync } from '../../services/password-policy.js';

/** Procedures that must remain reachable while a user must change their password. */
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

  if (!PASSWORD_EXPIRED_EXEMPT_PATHS.has(path) && typeof ctx.db?.select === 'function') {
    const db = ctx.db;
    const { id: userId, tenantId } = ctx.user;
    const state = resolvePasswordChangeStateSync(db, {
      userId,
      tenantId,
      authMethod: ctx.user.authMethod,
      readCreatedAt: () =>
        db
          .select({ createdAt: users.createdAt })
          .from(users)
          .where(and(eq(users.id, userId), eq(users.tenantId, tenantId)))
          .get()?.createdAt,
    });
    if (state.mustChange) {
      throwServerError({
        trpcCode: 'FORBIDDEN',
        errorCode: 'AUTH_PASSWORD_CHANGE_REQUIRED',
        message: 'Your password was set by an administrator and must be changed before continuing',
      });
    }
    if (state.expired) {
      throwServerError({
        trpcCode: 'FORBIDDEN',
        errorCode: 'AUTH_PASSWORD_EXPIRED',
        message: 'Your password has expired and must be changed before continuing',
      });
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
