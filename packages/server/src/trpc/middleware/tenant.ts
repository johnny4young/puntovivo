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
import {
  isBusinessWideProcedure,
  resolveInputRecordSite,
  withPairedSiteFilter,
} from './pairedRecordSite.js';
import { assertNotPairedDeviceForTenantWideAction, assertPairedDeviceSite } from './tenantSite.js';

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

const requireTenant = middleware(async ({ ctx, path, next }) => {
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

  return next({
    ctx: {
      ...ctx,
      tenantId: ctx.tenantId, // Now TypeScript knows tenantId is not null
    },
  });
});

/** Confine a paired terminal to its site, whether the input names a site, a record or nothing. */
const confineToPairedSite = middleware(async ({ ctx, path, getRawInput, next }) => {
  if (!ctx.tenantId || !ctx.pairedSiteId || STALE_SITE_HEADER_RECOVERY_PATHS.has(path)) {
    return next();
  }
  if (isBusinessWideProcedure(path)) {
    assertNotPairedDeviceForTenantWideAction({ ...ctx, tenantId: ctx.tenantId });
  }
  const rawInput = await getRawInput();
  const record =
    rawInput && typeof rawInput === 'object' && !Array.isArray(rawInput)
      ? (rawInput as Record<string, unknown>)
      : {};
  const requestedSiteId = path === 'transfers.create' ? record.fromSiteId : record.siteId;
  if (typeof requestedSiteId === 'string') assertPairedDeviceSite(ctx, requestedSiteId);
  // Contracts, payroll profiles and schedules name the site one level down.
  for (const nested of Object.values(record)) {
    const siteId = (nested as { siteId?: unknown } | null | undefined)?.siteId;
    if (typeof siteId === 'string') assertPairedDeviceSite(ctx, siteId);
  }
  assertPairedDeviceSite(ctx, resolveInputRecordSite(ctx.db, ctx.tenantId, path, record));

  const filtered = withPairedSiteFilter(path, rawInput, ctx.pairedSiteId);
  return filtered ? next({ getRawInput: async () => filtered }) : next();
});

export const tenantProcedure = protectedProcedure.use(requireTenant).use(confineToPairedSite);
