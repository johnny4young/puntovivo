/**
 * tRPC Context
 *
 * Request context with database, user, tenant, and site information.
 */

import { and, asc, eq } from 'drizzle-orm';
import type { FastifyRequest, FastifyReply } from 'fastify';
import type { DatabaseInstance } from '../db/index.js';
import { devices, deviceSessions, sites } from '../db/schema.js';
import { verifyAccessToken } from '../security/authTokens.js';
import type { AuthMethod } from '../security/authTokens.js';
import type { UserRole } from '@puntovivo/shared/roles';

export type SiteSelectionError =
  'DEVICE_PAIRED_SITE_MISMATCH' | 'SITE_HEADER_REQUIRED' | 'SITE_INVALID';

export interface Context {
  req: FastifyRequest;
  res: FastifyReply;
  db: DatabaseInstance;
  user: {
    id: string;
    email: string;
    role: UserRole;
    tenantId: string;
    /** Present for real JWT contexts; synthetic direct-caller tests may omit it. */
    sessionVersion?: number;
    familyId?: string;
    authMethod?: AuthMethod;
    authSessionExpiresAt?: number;
  } | null;
  tenantId: string | null;
  siteId: string | null;
  /** Registered device id parsed from `x-device-id`, when present. */
  requestDeviceId?: string | null | undefined;
  /** Authoritative device id bound to the JWT refresh family via `device_sessions`, when present. */
  boundDeviceId?: string | null | undefined;
  /** True when the caller forged an `x-device-id` that disagrees with its bound paired device. */
  deviceHeaderMismatch?: boolean | undefined;
  /** Site pinned to an authenticated paired device (`devices.paired_site_id`), when present. */
  pairedSiteId?: string | null | undefined;
  /** Non-null when site resolution rejected or refused an implicit multi-site fallback. */
  siteSelectionError?: SiteSelectionError | null | undefined;
}

export async function createContext({
  req,
  res,
}: {
  req: FastifyRequest;
  res: FastifyReply;
}): Promise<Context> {
  let user = null;
  let tenantId = null;
  let siteId: string | null = null;
  const deviceId = getHeaderValue(req.headers['x-device-id'])?.trim() || null;
  let boundDeviceId: string | null = null;
  let deviceHeaderMismatch = false;
  let pairedSiteId: string | null = null;
  let siteSelectionError: SiteSelectionError | null = null;

  const payload = await verifyAccessToken(req);
  if (payload) {
    user = {
      id: payload.userId,
      email: payload.email,
      role: payload.role,
      tenantId: payload.tenantId,
      sessionVersion: payload.sessionVersion,
      ...(payload.familyId ? { familyId: payload.familyId } : {}),
      ...(payload.authMethod ? { authMethod: payload.authMethod } : {}),
      ...(payload.authSessionExpiresAt !== undefined
        ? { authSessionExpiresAt: payload.authSessionExpiresAt }
        : {}),
    };
    tenantId = payload.tenantId;
  }

  // Resolve the active site for this request. Precedence:
  //   1. Session-bound device (`device_sessions` -> `devices.paired_site_id`)
  //      is authoritative even if `x-device-id` is omitted or forged; fall back
  //      to `x-device-id` when the session has no device binding yet.
  //   2. A paired device's `paired_site_id` pins the request to that site and
  //      rejects any conflicting `x-site-id` header (`DEVICE_PAIRED_SITE_MISMATCH`).
  //   3. Otherwise an explicit `x-site-id` header is honored ONLY when it names
  //      an active site owned by this tenant.
  //   4. When `x-site-id` is omitted, fallback to the sole active site ONLY for
  //      single-site tenants. Multi-site tenants receive `siteId = null` and
  //      `SITE_HEADER_REQUIRED` so writes never land silently in site #1.
  if (tenantId) {
    const requestedSiteId = getHeaderValue(req.headers['x-site-id'])?.trim() || null;

    if (user?.familyId) {
      const sessionBinding = await req.server.db
        .select({
          deviceId: deviceSessions.deviceId,
          pairedSiteId: devices.pairedSiteId,
          deviceIsActive: devices.isActive,
        })
        .from(deviceSessions)
        .innerJoin(devices, eq(deviceSessions.deviceId, devices.id))
        .where(
          and(
            eq(deviceSessions.refreshFamilyId, user.familyId),
            eq(deviceSessions.tenantId, tenantId),
            eq(deviceSessions.status, 'active'),
            eq(devices.tenantId, tenantId)
          )
        )
        .get();

      if (sessionBinding && sessionBinding.deviceIsActive) {
        boundDeviceId = sessionBinding.deviceId;
        pairedSiteId = sessionBinding.pairedSiteId ?? null;
        if (pairedSiteId && deviceId && deviceId !== boundDeviceId) {
          deviceHeaderMismatch = true;
        }
      }
    }

    if (!pairedSiteId && deviceId) {
      const device = await req.server.db
        .select({ pairedSiteId: devices.pairedSiteId })
        .from(devices)
        .where(
          and(eq(devices.id, deviceId), eq(devices.tenantId, tenantId), eq(devices.isActive, true))
        )
        .get();
      pairedSiteId = device?.pairedSiteId ?? null;
    }

    if (deviceHeaderMismatch) {
      siteId = null;
      siteSelectionError = 'DEVICE_PAIRED_SITE_MISMATCH';
    } else if (pairedSiteId) {
      if (requestedSiteId && requestedSiteId !== pairedSiteId) {
        siteId = null;
        siteSelectionError = 'DEVICE_PAIRED_SITE_MISMATCH';
      } else {
        const pairedSite = await req.server.db
          .select({ id: sites.id })
          .from(sites)
          .where(
            and(eq(sites.id, pairedSiteId), eq(sites.tenantId, tenantId), eq(sites.isActive, true))
          )
          .get();
        if (pairedSite) {
          siteId = pairedSite.id;
        } else {
          siteId = null;
          siteSelectionError = 'SITE_INVALID';
        }
      }
    } else if (requestedSiteId) {
      const requestedSite = await req.server.db
        .select({ id: sites.id })
        .from(sites)
        .where(
          and(eq(sites.id, requestedSiteId), eq(sites.tenantId, tenantId), eq(sites.isActive, true))
        )
        .get();

      if (requestedSite) {
        siteId = requestedSite.id;
      } else {
        siteId = null;
        siteSelectionError = 'SITE_INVALID';
      }
    } else {
      const activeSites = await req.server.db
        .select({ id: sites.id })
        .from(sites)
        .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
        .orderBy(asc(sites.name))
        .limit(2)
        .all();

      if (activeSites.length === 1) {
        siteId = activeSites[0]!.id;
      } else if (activeSites.length > 1) {
        siteId = null;
        siteSelectionError = 'SITE_HEADER_REQUIRED';
      } else {
        siteId = null;
      }
    }
  }

  return {
    req,
    res,
    db: req.server.db,
    user,
    tenantId,
    siteId,
    requestDeviceId: deviceId,
    boundDeviceId,
    deviceHeaderMismatch,
    pairedSiteId,
    siteSelectionError,
  };
}

function getHeaderValue(value: string | string[] | undefined): string | null {
  if (Array.isArray(value)) {
    return value[0] ?? null;
  }

  return value ?? null;
}
