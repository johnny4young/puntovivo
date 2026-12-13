/**
 * Tenant Middleware
 *
 * Ensures tenant context exists for multi-tenant operations and enforces
 * paired-device site boundaries centrally across all tenant procedures.
 */

import { TRPCError } from '@trpc/server';
import { throwServerError } from '../../lib/errorCodes.js';
import { middleware } from '../init.js';
import { protectedProcedure } from './auth.js';

/**
 * Bootstrap and discovery procedures that must stay reachable even when a
 * terminal's cached `x-site-id` header is stale after re-pairing.
 */
const STALE_SITE_HEADER_RECOVERY_PATHS = new Set([
  'sites.list',
  'auth.registerDevice',
  'auth.me',
  'auth.logout',
]);

const requireTenant = middleware(async ({ ctx, path, getRawInput, next }) => {
  if (!ctx.tenantId) {
    throw new TRPCError({
      code: 'FORBIDDEN',
      message: 'Restricted access - tenant context required',
    });
  }

  if (ctx.deviceHeaderMismatch) {
    throwServerError({
      trpcCode: 'FORBIDDEN',
      errorCode: 'DEVICE_PAIRED_SITE_MISMATCH',
      message: 'Device header does not match the paired terminal bound to this session',
    });
  }

  const isRecoveryPath = STALE_SITE_HEADER_RECOVERY_PATHS.has(path);

  if (!isRecoveryPath && ctx.siteSelectionError === 'DEVICE_PAIRED_SITE_MISMATCH') {
    throwServerError({
      trpcCode: 'FORBIDDEN',
      errorCode: 'DEVICE_PAIRED_SITE_MISMATCH',
      message:
        'This terminal is paired to a different site and cannot operate on the requested site',
    });
  }

  if (!isRecoveryPath && ctx.pairedSiteId && ctx.siteSelectionError === 'SITE_INVALID') {
    throwServerError({
      trpcCode: 'FORBIDDEN',
      errorCode: 'SITE_INVALID',
      message: 'The site paired to this terminal is inactive or unavailable',
    });
  }

  if (ctx.pairedSiteId && !isRecoveryPath) {
    const rawInput = await getRawInput();
    if (rawInput && typeof rawInput === 'object' && !Array.isArray(rawInput)) {
      const record = rawInput as Record<string, unknown>;
      if (
        typeof record.siteId === 'string' &&
        record.siteId.length > 0 &&
        record.siteId !== ctx.pairedSiteId
      ) {
        throwServerError({
          trpcCode: 'FORBIDDEN',
          errorCode: 'DEVICE_PAIRED_SITE_MISMATCH',
          message:
            'This terminal is paired to a different site and cannot operate on the requested site',
        });
      }
      if (
        path === 'transfers.create' &&
        typeof record.fromSiteId === 'string' &&
        record.fromSiteId.length > 0 &&
        record.fromSiteId !== ctx.pairedSiteId
      ) {
        throwServerError({
          trpcCode: 'FORBIDDEN',
          errorCode: 'DEVICE_PAIRED_SITE_MISMATCH',
          message: 'A paired terminal may only initiate transfers from its own paired site',
        });
      }
    }
  }

  return next({
    ctx: {
      ...ctx,
      tenantId: ctx.tenantId, // Now TypeScript knows tenantId is not null
    },
  });
});

export const tenantProcedure = protectedProcedure.use(requireTenant);
