/**
 * Multi-site isolation regression suite (#694 / H-122):
 *  1. Paired device (`devices.paired_site_id`) rejects mismatched `x-site-id` with FORBIDDEN.
 *  2. Missing `x-site-id` in a multi-site tenant does NOT silently fall back to site #1
 *     and rejects site-scoped operations with BAD_REQUEST (`SITE_HEADER_REQUIRED`), while
 *     single-site tenants preserve the automatic fallback.
 *  3. Reports & exports (`reports.profit.margin`, `reports.accounting.vouchers`,
 *     `reports.cash.reconciliation`, `reports.fiscal.list`) respect `pairedSiteId`.
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { randomUUID } from 'node:crypto';
import { eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  authRefreshFamilies,
  cashSessions,
  companies,
  devices,
  deviceSessions,
  sites,
  tenants,
  users,
} from '../db/schema.js';
import { signAccessToken } from '../security/authTokens.js';
import { createContext, type Context } from '../trpc/context.js';
import { appRouter } from '../trpc/router.js';

describe('Multi-site device pairing & x-site-id enforcement (#694)', () => {
  let server: PuntovivoServer;
  let tenantId: string;
  let userId: string;
  let userSessionVersion: number;
  let siteAId: string;
  let siteBId: string;
  let pairedDeviceAId: string;
  let unpairedDeviceId: string;
  let singleSiteTenantId: string;
  let singleSiteUserId: string;
  let singleSiteId: string;

  async function makeContext(opts: {
    forTenantId?: string;
    forUserId?: string;
    forEmail?: string;
    forSessionVersion?: number;
    forFamilyId?: string;
    siteIdHeader?: string;
    deviceIdHeader?: string;
  }): Promise<Context> {
    const tId = opts.forTenantId ?? tenantId;
    const uId = opts.forUserId ?? userId;
    const accessToken = signAccessToken(
      server.app,
      {
        id: uId,
        email: opts.forEmail ?? 'admin@localhost',
        role: 'admin',
        tenantId: tId,
        sessionVersion: opts.forSessionVersion ?? userSessionVersion,
      },
      undefined,
      opts.forFamilyId
    );
    const req = {
      server: server.app,
      headers: {
        authorization: `Bearer ${accessToken}`,
        ...(opts.siteIdHeader ? { 'x-site-id': opts.siteIdHeader } : {}),
        ...(opts.deviceIdHeader ? { 'x-device-id': opts.deviceIdHeader } : {}),
      },
    } as unknown as Context['req'];
    return createContext({ req, res: {} as Context['res'] });
  }

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const now = new Date().toISOString();

    const admin = await db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
    if (!admin) throw new Error('Expected seeded admin');
    tenantId = admin.tenantId;
    userId = admin.id;
    userSessionVersion = admin.sessionVersion;

    const company = await db.select().from(companies).where(eq(companies.tenantId, tenantId)).get();
    const mainSite = await db.select().from(sites).where(eq(sites.tenantId, tenantId)).get();
    if (!company || !mainSite) throw new Error('Expected seeded company & main site');
    siteAId = mainSite.id;
    siteBId = nanoid();
    pairedDeviceAId = nanoid();
    unpairedDeviceId = nanoid();

    await db.insert(sites).values({
      id: siteBId,
      tenantId,
      companyId: company.id,
      name: 'Sucursal Norte',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });

    await db.insert(devices).values([
      {
        id: pairedDeviceAId,
        tenantId,
        kind: 'hub_client',
        name: 'Caja Paired A',
        registeredByUserId: userId,
        authorityRole: 'hub_client',
        pairedSiteId: siteAId,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      },
      {
        id: unpairedDeviceId,
        tenantId,
        kind: 'web',
        name: 'Admin Web Browser',
        registeredByUserId: userId,
        pairedSiteId: null,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      },
    ]);

    // Seed an open cash session on Site A and one on Site B to verify report scoping
    await db.insert(cashSessions).values([
      {
        id: nanoid(),
        tenantId,
        siteId: siteAId,
        cashierId: userId,
        registerName: 'Caja A1',
        openingFloat: 100_000,
        openingCountDenominations: [],
        expectedBalance: 100_000,
        status: 'open',
        openedAt: now,
        createdAt: now,
        updatedAt: now,
      },
      {
        id: nanoid(),
        tenantId,
        siteId: siteBId,
        cashierId: userId,
        registerName: 'Caja B1',
        openingFloat: 150_000,
        openingCountDenominations: [],
        expectedBalance: 150_000,
        status: 'open',
        openedAt: now,
        createdAt: now,
        updatedAt: now,
      },
    ]);

    // Seed a separate single-site tenant to verify single-site fallback remains intact
    singleSiteTenantId = nanoid();
    singleSiteUserId = nanoid();
    singleSiteId = nanoid();
    const singleCompanyId = nanoid();
    await db.insert(tenants).values({
      id: singleSiteTenantId,
      name: 'Single Site Store',
      slug: `single-${singleSiteTenantId}`,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(companies).values({
      id: singleCompanyId,
      tenantId: singleSiteTenantId,
      name: 'Single Co',
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(sites).values({
      id: singleSiteId,
      tenantId: singleSiteTenantId,
      companyId: singleCompanyId,
      name: 'Only Site',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(users).values({
      id: singleSiteUserId,
      tenantId: singleSiteTenantId,
      email: `single-${singleSiteUserId}@local.test`,
      name: 'Single Admin',
      passwordHash: admin.passwordHash,
      role: 'admin',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
  });

  afterAll(async () => {
    await server.close();
  });

  it('rejects a terminal paired to Site A when sending x-site-id of Site B while keeping sites.list recoverable', async () => {
    const ctx = await makeContext({
      deviceIdHeader: pairedDeviceAId,
      siteIdHeader: siteBId,
    });
    expect(ctx.pairedSiteId).toBe(siteAId);
    expect(ctx.siteId).toBeNull();
    expect(ctx.siteSelectionError).toBe('DEVICE_PAIRED_SITE_MISMATCH');

    // Recovery discovery still works and returns ONLY the paired site so the UI heals stale localStorage.
    const listed = await appRouter.createCaller(ctx).sites.list();
    expect(listed.items.map(s => s.id)).toEqual([siteAId]);
    expect(listed.activeSiteId).toBe(siteAId);

    // Every operational endpoint rejects the mismatched site header with FORBIDDEN.
    await expect(appRouter.createCaller(ctx).cashSessions.getActive({})).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });
  });

  it('preserves pairedSiteId across auth.registerDevice re-registrations and enforces session-bound pairing even if x-device-id is omitted or forged', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const adminCtx = await makeContext({ siteIdHeader: siteAId });
    const adminCaller = appRouter.createCaller(adminCtx);
    const pairing = await adminCaller.authority.createPairingCode({
      siteId: siteAId,
      expiresInMinutes: 10,
    });
    const registered = await adminCaller.auth.registerDevice({
      kind: 'hub_client',
      name: 'Caja Re-login Test',
      pairingCode: pairing.code,
    });

    // Re-registering without input.siteId (normal login path) must preserve pairedSiteId.
    await adminCaller.auth.registerDevice({
      kind: 'hub_client',
      name: 'Caja Re-login Test',
      deviceId: registered.deviceId,
    });
    const afterRelogin = await db
      .select({ pairedSiteId: devices.pairedSiteId })
      .from(devices)
      .where(eq(devices.id, registered.deviceId))
      .get();
    expect(afterRelogin?.pairedSiteId).toBe(siteAId);

    // Re-registering with a different siteId must fail closed.
    await expect(
      adminCaller.auth.registerDevice({
        kind: 'hub_client',
        name: 'Caja Re-login Test',
        deviceId: registered.deviceId,
        siteId: siteBId,
      })
    ).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });

    // Bind a refresh family to the paired device and verify omitting or forging x-device-id cannot bypass pairing.
    const familyId = nanoid();
    await db.insert(authRefreshFamilies).values({
      id: familyId,
      tenantId,
      userId,
      currentJti: nanoid(),
      expiresAt: new Date(Date.now() + 3600_000).toISOString(),
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(deviceSessions).values({
      id: nanoid(),
      tenantId,
      deviceId: registered.deviceId,
      userId,
      refreshFamilyId: familyId,
      status: 'active',
      createdAt: now,
      updatedAt: now,
    });

    // Omitted x-device-id still inherits pairedSiteId from the session binding!
    const omittedDeviceCtx = await makeContext({
      forFamilyId: familyId,
      siteIdHeader: siteBId,
    });
    expect(omittedDeviceCtx.pairedSiteId).toBe(siteAId);
    expect(omittedDeviceCtx.siteSelectionError).toBe('DEVICE_PAIRED_SITE_MISMATCH');

    // Forged x-device-id (pointing to unpairedDeviceId) fails closed even on sites.list!
    const forgedDeviceCtx = await makeContext({
      forFamilyId: familyId,
      deviceIdHeader: unpairedDeviceId,
      siteIdHeader: siteBId,
    });
    expect(forgedDeviceCtx.deviceHeaderMismatch).toBe(true);
    await expect(appRouter.createCaller(forgedDeviceCtx).sites.list()).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });
  });

  it('blocks tenant-wide day-close/receivables/accounting preference mutations and site deactivation on paired devices', async () => {
    const pairedCtx = await makeContext({
      deviceIdHeader: pairedDeviceAId,
      siteIdHeader: siteAId,
    });
    const pairedCaller = appRouter.createCaller(pairedCtx);

    await expect(
      pairedCaller.reports.dayClose.preview({ date: '2026-06-01' })
    ).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });

    await expect(pairedCaller.reports.receivables.negativeBalances({})).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });

    await expect(
      pairedCaller.reports.accounting.rememberSite({ siteId: siteAId })
    ).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });

    // Central middleware blocks cross-site input.siteId on arbitrary routers (e.g., sequentials).
    await expect(pairedCaller.sequentials.list({ siteId: siteBId })).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });

    // Deactivating or deleting a site with active paired devices is rejected.
    const adminCtx = await makeContext({ siteIdHeader: siteAId });
    const adminCaller = appRouter.createCaller(adminCtx);
    await expect(adminCaller.sites.update({ id: siteAId, isActive: false })).rejects.toThrow(
      /active paired devices/i
    );
  });

  it('pins a paired terminal to its pairedSiteId when header matches or is omitted', async () => {
    const ctxMatching = await makeContext({
      deviceIdHeader: pairedDeviceAId,
      siteIdHeader: siteAId,
    });
    expect(ctxMatching.siteId).toBe(siteAId);
    expect(ctxMatching.siteSelectionError).toBeNull();

    const ctxOmitted = await makeContext({
      deviceIdHeader: pairedDeviceAId,
    });
    expect(ctxOmitted.siteId).toBe(siteAId);
    expect(ctxOmitted.siteSelectionError).toBeNull();
  });

  it('rejects missing x-site-id on multi-site tenants while preserving fallback for single-site tenants', async () => {
    const multiCtx = await makeContext({});
    expect(multiCtx.siteId).toBeNull();
    expect(multiCtx.siteSelectionError).toBe('SITE_HEADER_REQUIRED');

    // Site discovery (`sites.list`) still works so the UI can let the operator pick a site,
    // returning activeSiteId: null instead of silently selecting Site A.
    const listed = await appRouter.createCaller(multiCtx).sites.list();
    expect(listed.activeSiteId).toBeNull();
    expect(listed.items).toHaveLength(2);

    // Site-scoped write fails explicitly with BAD_REQUEST / SITE_HEADER_REQUIRED
    const writeCtx = await makeContext({ deviceIdHeader: unpairedDeviceId });
    (writeCtx.req.headers as Record<string, string>)['x-puntovivo-envelope'] = JSON.stringify({
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    });
    await expect(
      appRouter.createCaller(writeCtx).cashSessions.open({
        registerName: 'Caja Sin Sede',
        openingFloat: 50_000,
        openingCountDenominations: [],
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: { errorCode: 'SITE_HEADER_REQUIRED' },
    });

    const singleCtx = await makeContext({
      forTenantId: singleSiteTenantId,
      forUserId: singleSiteUserId,
      forEmail: `single-${singleSiteUserId}@local.test`,
      forSessionVersion: 1,
    });
    expect(singleCtx.siteId).toBe(singleSiteId);
    expect(singleCtx.siteSelectionError).toBeNull();
  });

  it('scopes reports and exports to pairedSiteId and rejects cross-site report queries', async () => {
    const pairedCtx = await makeContext({
      deviceIdHeader: pairedDeviceAId,
      siteIdHeader: siteAId,
    });
    const caller = appRouter.createCaller(pairedCtx);

    // Cash reconciliation report on paired terminal A only sees Site A's open session
    const cashReport = await caller.reports.cash.reconciliation({});
    expect(cashReport.bySite.map(row => row.siteId)).toEqual([siteAId]);
    expect(cashReport.summary.openSessionCount).toBe(1);

    // Explicit cross-site profit report request from paired terminal A is rejected with FORBIDDEN
    await expect(
      caller.reports.profit.margin({
        fromDay: '2026-01-01',
        toDay: '2026-12-31',
        siteId: siteBId,
      })
    ).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });

    // Explicit cross-site accounting voucher export is rejected with FORBIDDEN
    await expect(
      caller.reports.accounting.vouchers({
        from: '2026-01-01',
        to: '2026-12-31',
        siteId: siteBId,
      })
    ).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });

    // Explicit cross-site cashSessions.getActive is rejected with FORBIDDEN
    await expect(caller.cashSessions.getActive({ siteId: siteBId })).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });

    // Unpaired admin sees both sites in cash reconciliation
    const unpairedCtx = await makeContext({ siteIdHeader: siteAId });
    const fullCashReport = await appRouter
      .createCaller(unpairedCtx)
      .reports.cash.reconciliation({});
    expect(fullCashReport.bySite.map(row => row.siteId).sort()).toEqual([siteAId, siteBId].sort());
    expect(fullCashReport.summary.openSessionCount).toBe(2);
  });
});
