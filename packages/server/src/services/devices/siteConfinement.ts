/**
 * Which site, if any, a request's terminal is confined to.
 *
 * Only hub clients are confined. The hub machine also records a site, but it
 * closes the day and reports for the whole tenant.
 *
 * @module services/devices/siteConfinement
 */
import { and, eq, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { devices, deviceSessions } from '../../db/schema.js';

/** Null `authority_role` predates the column, so the device kind decides. */
export const isHubClientDevice = sql`coalesce(${devices.authorityRole}, ${devices.kind}) = 'hub_client'`;

const confinedSiteId = sql<
  string | null
>`case when ${isHubClientDevice} then ${devices.pairedSiteId} end`;

export interface DeviceSiteConfinement {
  /** Device bound to the session, which outranks whatever the header claims. */
  boundDeviceId: string | null;
  pairedSiteId: string | null;
  deviceHeaderMismatch: boolean;
}

export function firstHeaderValue(value: string | string[] | undefined): string | null {
  return (Array.isArray(value) ? value[0] : value)?.trim() || null;
}

export async function resolveDeviceSiteConfinement(
  db: DatabaseInstance,
  args: { tenantId: string; familyId?: string | null | undefined; deviceId: string | null }
): Promise<DeviceSiteConfinement> {
  let boundDeviceId: string | null = null;

  if (args.familyId) {
    const bound = await db
      .select({ deviceId: devices.id, pairedSiteId: confinedSiteId })
      .from(deviceSessions)
      .innerJoin(devices, eq(deviceSessions.deviceId, devices.id))
      .where(
        and(
          eq(deviceSessions.refreshFamilyId, args.familyId),
          eq(deviceSessions.tenantId, args.tenantId),
          eq(deviceSessions.status, 'active'),
          eq(devices.tenantId, args.tenantId),
          eq(devices.isActive, true)
        )
      )
      .get();
    boundDeviceId = bound?.deviceId ?? null;
    if (bound?.pairedSiteId) {
      return {
        boundDeviceId,
        pairedSiteId: bound.pairedSiteId,
        deviceHeaderMismatch: args.deviceId !== null && args.deviceId !== bound.deviceId,
      };
    }
  }

  const named = args.deviceId
    ? await db
        .select({ pairedSiteId: confinedSiteId })
        .from(devices)
        .where(
          and(
            eq(devices.id, args.deviceId),
            eq(devices.tenantId, args.tenantId),
            eq(devices.isActive, true)
          )
        )
        .get()
    : undefined;
  return { boundDeviceId, pairedSiteId: named?.pairedSiteId ?? null, deviceHeaderMismatch: false };
}
