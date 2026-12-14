import { TRPCError } from '@trpc/server';
import { and, asc, eq, ne } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { sites } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import type { Context } from '../context.js';

/**
 * Multi-tenant site-scope guard.
 *
 * Assert that `siteId` belongs to `tenantId` before any procedure operates on
 * it, so a user can never reach a site from another tenant. Shared by every
 * router that accepts a `siteId` (inventory, sites, sequentials, peripherals)
 * instead of copy-pasting the same check per router. Throws `NOT_FOUND` when
 * the site does not exist for the tenant; returns the row for callers that
 * want it.
 */
export async function ensureTenantSite(db: DatabaseInstance, tenantId: string, siteId: string) {
  const site = await db
    .select()
    .from(sites)
    .where(and(eq(sites.id, siteId), eq(sites.tenantId, tenantId)))
    .get();

  if (!site) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'Site not found' });
  }

  return site;
}

/**
 * Assert that a target site is permitted for the calling context's paired
 * device. Throws `FORBIDDEN` (`DEVICE_PAIRED_SITE_MISMATCH`) when a terminal
 * paired to site A tries to query or mutate site B.
 */
export function assertPairedDeviceSite(
  ctx: Pick<Context, 'pairedSiteId'>,
  targetSiteId: string | null | undefined
): void {
  if (ctx.pairedSiteId && targetSiteId && targetSiteId !== ctx.pairedSiteId) {
    throwServerError({
      trpcCode: 'FORBIDDEN',
      errorCode: 'DEVICE_PAIRED_SITE_MISMATCH',
      message:
        'This terminal is paired to a different site and cannot operate on the requested site',
    });
  }
}

/**
 * Same boundary for a stored record. A record without a resolvable site is
 * refused: it cannot be shown to belong to this terminal.
 */
export function assertPairedDeviceRecordSite(
  ctx: Pick<Context, 'pairedSiteId'>,
  recordSiteId: string | null | undefined
): void {
  if (ctx.pairedSiteId) assertPairedDeviceSite(ctx, recordSiteId ?? 'unresolved');
}

/**
 * Reject tenant-wide operations (such as the day close) from a paired terminal
 * when the business has other active sites. With a single site both scopes are
 * the same, so the till keeps working.
 */
export function assertNotPairedDeviceForTenantWideAction(
  ctx: Pick<Context, 'db' | 'pairedSiteId'> & { tenantId: string }
): void {
  if (!ctx.pairedSiteId) return;
  const otherSite = ctx.db
    .select({ id: sites.id })
    .from(sites)
    .where(
      and(
        eq(sites.tenantId, ctx.tenantId),
        eq(sites.isActive, true),
        ne(sites.id, ctx.pairedSiteId)
      )
    )
    .limit(1)
    .get();
  if (otherSite) {
    throwServerError({
      trpcCode: 'FORBIDDEN',
      errorCode: 'DEVICE_PAIRED_SITE_MISMATCH',
      message: 'A site-paired terminal cannot access tenant-wide operations across other sites',
    });
  }
}

/**
 * Require a resolved site on a site-scoped request. Rejects paired-device
 * mismatches with `FORBIDDEN`, invalid/inactive site headers with `SITE_INVALID`,
 * and missing `x-site-id` headers on multi-site tenants with `SITE_HEADER_REQUIRED`.
 */
export function requireRequestSiteId(
  ctx: Pick<Context, 'siteId' | 'pairedSiteId' | 'siteSelectionError'> &
    Partial<Pick<Context, 'db' | 'tenantId'>>
): string {
  if (ctx.siteSelectionError === 'DEVICE_PAIRED_SITE_MISMATCH') {
    throwServerError({
      trpcCode: 'FORBIDDEN',
      errorCode: 'DEVICE_PAIRED_SITE_MISMATCH',
      message:
        'This terminal is paired to a different site and cannot operate on the requested site',
    });
  }
  if (ctx.siteSelectionError === 'SITE_INVALID') {
    throwServerError({
      trpcCode: ctx.pairedSiteId ? 'FORBIDDEN' : 'BAD_REQUEST',
      errorCode: 'SITE_INVALID',
      message: ctx.pairedSiteId
        ? 'The site paired to this terminal is inactive or unavailable'
        : 'The requested x-site-id does not match an active site for this tenant',
    });
  }
  if (ctx.siteSelectionError === 'SITE_HEADER_REQUIRED') {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SITE_HEADER_REQUIRED',
      message: 'An explicit active x-site-id header is required for multi-site tenants',
    });
  }
  if (!ctx.siteId) {
    // Direct tRPC callers (e.g. unit tests bypassing HTTP context resolution)
    // may omit `siteId` on a single-site tenant. Preserve single-site fallback
    // while failing closed for multi-site tenants and zero-site tenants.
    if (ctx.db && ctx.tenantId && !ctx.pairedSiteId) {
      const activeSites = ctx.db
        .select({ id: sites.id })
        .from(sites)
        .where(and(eq(sites.tenantId, ctx.tenantId), eq(sites.isActive, true)))
        .orderBy(asc(sites.name))
        .limit(2)
        .all();
      if (activeSites.length === 1 && activeSites[0]) {
        return activeSites[0].id;
      }
    }
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SITE_HEADER_REQUIRED',
      message: 'An explicit active x-site-id header is required for multi-site tenants',
    });
  }
  assertPairedDeviceSite(ctx, ctx.siteId);
  return ctx.siteId;
}

/**
 * Resolve the target site for a write path that historically fell back to the
 * primary site. Single-site tenants retain the sole-site fallback; multi-site
 * tenants fail closed with `SITE_HEADER_REQUIRED` when no site is provided.
 */
export function resolveWriteSiteIdOrRejectMultiSite(
  db: DatabaseInstance,
  tenantId: string,
  preferredSiteId: string | null | undefined,
  pairedSiteId?: string | null | undefined
): string | null {
  if (pairedSiteId) {
    if (preferredSiteId && preferredSiteId !== pairedSiteId) {
      throwServerError({
        trpcCode: 'FORBIDDEN',
        errorCode: 'DEVICE_PAIRED_SITE_MISMATCH',
        message:
          'This terminal is paired to a different site and cannot operate on the requested site',
      });
    }
    return pairedSiteId;
  }
  if (preferredSiteId) {
    return preferredSiteId;
  }
  const activeSites = db
    .select({ id: sites.id })
    .from(sites)
    .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
    .orderBy(asc(sites.name))
    .limit(2)
    .all();
  if (activeSites.length > 1) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SITE_HEADER_REQUIRED',
      message: 'An explicit active x-site-id header is required for multi-site tenants',
    });
  }
  return activeSites[0]?.id ?? null;
}

/**
 * Resolve the effective site filter for reports and exports.
 *
 * - Paired devices are strictly confined to `ctx.pairedSiteId` (an explicit
 *   different `requestedSiteId` throws `FORBIDDEN`; omitting it scopes the
 *   report to `ctx.pairedSiteId` instead of leaking tenant-wide data).
 * - Unpaired admin/manager requests may omit `requestedSiteId` for tenant-wide
 *   reads or pass a specific tenant-owned `requestedSiteId`.
 */
export async function resolveReportScopedSiteId(
  ctx: Pick<Context, 'db' | 'pairedSiteId'> & { tenantId: string },
  requestedSiteId?: string | null
): Promise<string | undefined> {
  if (ctx.pairedSiteId) {
    if (requestedSiteId && requestedSiteId !== ctx.pairedSiteId) {
      throwServerError({
        trpcCode: 'FORBIDDEN',
        errorCode: 'DEVICE_PAIRED_SITE_MISMATCH',
        message:
          'This terminal is paired to a different site and cannot access reports for another site',
      });
    }
    await ensureTenantSite(ctx.db, ctx.tenantId, ctx.pairedSiteId);
    return ctx.pairedSiteId;
  }
  if (requestedSiteId) {
    await ensureTenantSite(ctx.db, ctx.tenantId, requestedSiteId);
    return requestedSiteId;
  }
  return undefined;
}
