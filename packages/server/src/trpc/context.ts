/**
 * tRPC Context
 *
 * Request context with database, user, tenant, and site information.
 */

import { and, asc, eq } from 'drizzle-orm';
import type { FastifyRequest, FastifyReply } from 'fastify';
import type { DatabaseInstance } from '../db/index.js';
import { sites } from '../db/schema.js';
import { verifyAccessToken } from '../security/authTokens.js';
import {
  firstHeaderValue,
  resolveDeviceSiteConfinement,
} from '../services/devices/siteConfinement.js';
import type { AuthMethod } from '../security/authTokens.js';
import type { UserRole } from '@puntovivo/shared/roles';

export type SiteSelectionError =
  | 'DEVICE_PAIRED_SITE_MISMATCH'
  | 'SITE_HEADER_REQUIRED'
  | 'SITE_INVALID';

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
  const deviceId = firstHeaderValue(req.headers['x-device-id']);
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

  // The paired site always wins over the header. Without one, the header must name
  // an active site of this tenant, and its absence is tolerated only with a single site.
  if (tenantId) {
    const requestedSiteId = firstHeaderValue(req.headers['x-site-id']);

    const confinement = await resolveDeviceSiteConfinement(req.server.db, {
      tenantId,
      familyId: user?.familyId,
      deviceId,
    });
    boundDeviceId = confinement.boundDeviceId;
    deviceHeaderMismatch = confinement.deviceHeaderMismatch;
    pairedSiteId = confinement.pairedSiteId;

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
