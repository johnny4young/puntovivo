/**
 * Multi-site isolation regression suite:
 *  1. Paired device (`devices.paired_site_id`) rejects mismatched `x-site-id` with FORBIDDEN.
 *  2. Missing `x-site-id` in a multi-site tenant does NOT silently fall back to site #1
 *     and rejects site-scoped operations with BAD_REQUEST (`SITE_HEADER_REQUIRED`), while
 *     single-site tenants preserve the automatic fallback.
 *  3. Reports & exports (`reports.profit.margin`, `reports.accounting.vouchers`,
 *     `reports.cash.reconciliation`, `reports.fiscal.list`) respect `pairedSiteId`.
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { randomUUID } from 'node:crypto';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  authRefreshFamilies,
  cashSessions,
  companies,
  devices,
  deviceSessions,
  fiscalNumberingResolutions,
  initialInventory,
  inventoryBalances,
  inventoryMovements,
  managerApprovalRequests,
  paymentOutbox,
  products,
  providers,
  purchases,
  sales,
  sequentials,
  sites,
  tenants,
  transferOrders,
  units,
  users,
} from '../db/schema.js';
import { SseManager } from '../realtime/sse/manager.js';
import { signAccessToken } from '../security/authTokens.js';
import { createContext, type Context } from '../trpc/context.js';
import {
  isBusinessWideProcedure,
  PAIRED_SITE_PROCEDURES,
  SITE_OPTIONAL_BY_DESIGN,
  withPairedSiteFilter,
} from '../trpc/middleware/pairedRecordSite.js';
import { appRouter } from '../trpc/router.js';

interface InputSchema {
  shape?: Record<string, { safeParse: (value: unknown) => { success: boolean } }>;
  unwrap?: () => InputSchema;
}

/** The `siteId` of an input, also when the whole input is optional. */
function siteIdField(input: InputSchema | undefined) {
  let schema = input;
  while (schema && !schema.shape && schema.unwrap) schema = schema.unwrap();
  return schema?.shape?.siteId;
}

describe('Multi-site device pairing & x-site-id enforcement', () => {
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
    forRole?: 'admin' | 'manager' | 'cashier';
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
        role: opts.forRole ?? 'admin',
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
      issuedAt: now,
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
        denominations: [],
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

  async function seedCashier(forTenantId = tenantId) {
    const id = nanoid();
    const email = `cashier-${id}@local.test`;
    await getDatabase().insert(users).values({
      id,
      tenantId: forTenantId,
      email,
      name: 'Cajero',
      passwordHash: 'unused',
      role: 'cashier',
      isActive: true,
      createdAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    });
    return appRouter.createCaller(
      await makeContext({
        forTenantId,
        forUserId: id,
        forEmail: email,
        forSessionVersion: 1,
        forRole: 'cashier',
        siteIdHeader: forTenantId === tenantId ? siteAId : singleSiteId,
      })
    );
  }

  /** A hub client that registered before a site was required. */
  function seedUnpairedTill() {
    const id = nanoid();
    getDatabase()
      .insert(devices)
      .values({
        id,
        tenantId,
        kind: 'hub_client',
        name: 'Caja sin sede',
        registeredByUserId: userId,
        authorityRole: 'hub_client',
      })
      .run();
    return id;
  }

  it('asks a new terminal of a multi-site business for its site', async () => {
    const db = getDatabase();
    const cashier = await seedCashier();
    const refused = { cause: { errorCode: 'DEVICE_SITE_AUTHORIZATION_REQUIRED' } };
    const till = { kind: 'hub_client' as const, name: 'Caja sin sede' };
    const devicesBefore = db.select().from(devices).all().length;
    await expect(cashier.auth.registerDevice(till)).rejects.toMatchObject(refused);
    expect(db.select().from(devices).all()).toHaveLength(devicesBefore);

    const desktop = await cashier.auth.registerDevice({ kind: 'desktop', name: 'Equipo' });
    await expect(cashier.auth.registerDevice({ ...till, ...desktop })).rejects.toMatchObject(
      refused
    );

    const deviceId = seedUnpairedTill();
    await expect(cashier.auth.registerDevice({ ...till, deviceId })).resolves.toMatchObject({
      deviceId,
    });

    const onlySite = await seedCashier(singleSiteTenantId);
    await expect(onlySite.auth.registerDevice(till)).resolves.toBeDefined();
  });

  it('registers nothing when the pairing code cannot be claimed', async () => {
    const db = getDatabase();
    const admin = appRouter.createCaller(await makeContext({ siteIdHeader: siteAId }));
    const { code } = await admin.authority.createPairingCode({
      siteId: siteBId,
      expiresInMinutes: 10,
    });
    const before = db.select().from(devices).all().length;
    const cashier = await seedCashier();
    await expect(
      cashier.auth.registerDevice({ kind: 'web', name: 'Navegador', pairingCode: code })
    ).rejects.toMatchObject({ cause: { errorCode: 'AUTHORITY_DEVICE_NOT_REVOKABLE' } });
    expect(db.select().from(devices).all()).toHaveLength(before);
    await expect(
      cashier.auth.registerDevice({ kind: 'hub_client', name: 'Caja', pairingCode: code })
    ).resolves.toBeDefined();
  });

  it('moves a paired terminal to another site with a code for that site', async () => {
    const db = getDatabase();
    const cashier = await seedCashier();
    const deviceId = seedUnpairedTill();
    db.update(devices).set({ pairedSiteId: siteAId }).where(eq(devices.id, deviceId)).run();
    const move = { kind: 'hub_client' as const, name: 'Caja', deviceId, siteId: siteBId };
    await expect(cashier.auth.registerDevice(move)).rejects.toMatchObject({
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });
    const admin = appRouter.createCaller(await makeContext({ siteIdHeader: siteAId }));
    const { code } = await admin.authority.createPairingCode({
      siteId: siteBId,
      expiresInMinutes: 10,
    });
    await cashier.auth.registerDevice({ ...move, pairingCode: code });
    expect(db.select().from(devices).where(eq(devices.id, deviceId)).get()).toMatchObject({
      pairedSiteId: siteBId,
    });
  });

  it('adjusts the stock a paired terminal is shown, not the business total', async () => {
    const db = getDatabase();
    const productId = nanoid();
    db.insert(products)
      .values({
        id: productId,
        tenantId,
        name: 'Panela dos sedes',
        sku: `ISO-${nanoid(6)}`,
        initialCost: 100,
        tracksStock: true,
        isActive: true,
      })
      .run();
    const onHand = (siteId: string) =>
      db
        .select()
        .from(inventoryBalances)
        .where(
          and(eq(inventoryBalances.siteId, siteId), eq(inventoryBalances.productId, productId))
        )
        .get()?.onHand;
    db.insert(inventoryBalances)
      .values([
        { id: nanoid(), tenantId, siteId: siteAId, productId, onHand: 40 },
        { id: nanoid(), tenantId, siteId: siteBId, productId, onHand: 2 },
      ])
      .run();
    db.update(devices).set({ activeUserId: userId }).where(eq(devices.id, pairedDeviceAId)).run();
    const adjust = async (deviceIdHeader: string, newStock: number) => {
      const ctx = await makeContext({ deviceIdHeader, siteIdHeader: siteAId });
      (ctx.req.headers as Record<string, string>)['x-puntovivo-envelope'] = JSON.stringify({
        operationId: randomUUID(),
        idempotencyKey: randomUUID(),
        clientCreatedAt: new Date().toISOString(),
      });
      const caller = appRouter.createCaller(ctx);
      const shown = (await caller.inventory.productStock({ productId })).stock;
      await caller.inventory.adjustStock({ productId, newStock, notes: 'Conteo' });
      return shown;
    };
    expect(await adjust(pairedDeviceAId, 41)).toBe(40);
    expect([onHand(siteAId), onHand(siteBId)]).toEqual([41, 2]);
    const movement = db
      .select()
      .from(inventoryMovements)
      .where(eq(inventoryMovements.productId, productId))
      .get();
    expect(movement).toMatchObject({ quantity: 1, previousStock: 42, newStock: 43 });
    // Elsewhere the figure is the business total.
    expect(await adjust(unpairedDeviceId, 44)).toBe(43);
    expect([onHand(siteAId), onHand(siteBId)]).toEqual([42, 2]);
  });

  it('shows a paired terminal the day and the stock of its own site', async () => {
    const db = getDatabase();
    const productId = nanoid();
    db.insert(products)
      .values({
        id: productId,
        tenantId,
        name: 'Arroz dos sedes',
        sku: `ISO-${nanoid(6)}`,
        minStock: 5,
        initialCost: 100,
        tracksStock: true,
        isActive: true,
      })
      .run();
    db.insert(inventoryBalances)
      .values([
        { id: nanoid(), tenantId, siteId: siteAId, productId, onHand: 2 },
        { id: nanoid(), tenantId, siteId: siteBId, productId, onHand: 40 },
      ])
      .run();
    const paired = appRouter.createCaller(
      await makeContext({ deviceIdHeader: pairedDeviceAId, siteIdHeader: siteAId })
    );
    const owner = appRouter.createCaller(await makeContext({ siteIdHeader: siteAId }));

    const query = { page: 1, perPage: 50, search: 'Arroz dos sedes' };
    const row = { stock: 2, isLowStock: true, inventoryValue: 200 };
    const ownStock = await paired.inventory.listStock(query);
    expect(ownStock.items).toMatchObject([row]);
    expect(ownStock.summary).toEqual({ totalUnits: 2, totalValue: 200, lowStockCount: 1 });
    expect((await owner.inventory.listStock(query)).items).toMatchObject([
      { stock: 42, isLowStock: false, inventoryValue: 4_200 },
    ]);
    expect((await paired.inventory.listStock({ ...query, lowStockOnly: true })).totalItems).toBe(1);
    // The pool keeps one value per business, shared by units.
    db.update(products)
      .set({ inventoryValueCents: 840_000, cogsValueCents: 0, valuationQuantity: 42 })
      .where(eq(products.id, productId))
      .run();
    expect((await paired.inventory.listStock(query)).items[0]?.inventoryValue).toBe(400);
    // With another site oversold its share would exceed the whole pool.
    const balanceB = and(
      eq(inventoryBalances.siteId, siteBId),
      eq(inventoryBalances.productId, productId)
    );
    db.update(inventoryBalances).set({ onHand: -1 }).where(balanceB).run();
    expect((await paired.inventory.listStock(query)).items[0]?.inventoryValue).toBe(200);
    db.update(inventoryBalances).set({ onHand: 40 }).where(balanceB).run();
    const unitId = nanoid();
    db.insert(units)
      .values({ id: unitId, tenantId, name: 'Unidad', abbreviation: `U${nanoid(4)}` })
      .run();
    const entry = (siteId: string) => ({
      id: nanoid(),
      tenantId,
      productId,
      unitId,
      siteId,
      mode: 'initial' as const,
      quantity: 1,
      normalizedQuantity: 1,
      previousStock: 0,
      newStock: 1,
      createdBy: userId,
    });
    const own = entry(siteAId);
    db.insert(initialInventory)
      .values([own, entry(siteBId)])
      .run();
    const entries = { page: 1, perPage: 50, productId };
    expect((await paired.inventory.listEntries(entries)).items.map(item => item.id)).toEqual([
      own.id,
    ]);
    expect((await owner.inventory.listEntries(entries)).totalItems).toBe(2);
    const lowStock = (await paired.dashboard.summary()).lowStockItems;
    expect(lowStock.find(item => item.productId === productId)).toMatchObject({ stock: 2 });

    const today = await paired.operations.today();
    expect(today.registers.map(register => register.siteId)).toEqual([siteAId]);
    expect(new Set((await owner.operations.today()).registers.map(r => r.siteId))).toEqual(
      new Set([siteAId, siteBId])
    );
  });

  it('keeps business-wide figures off a paired terminal while there are other sites', async () => {
    const ctx = await makeContext({ deviceIdHeader: pairedDeviceAId, siteIdHeader: siteAId });
    const paired = appRouter.createCaller(ctx);
    const refused = { cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' } };
    await expect(paired.operations.morningRecap()).rejects.toMatchObject(refused);
    await expect(paired.payments.methodBreakdown({ windowDays: 7 })).rejects.toMatchObject(refused);
    await expect(paired.workforce.payroll.policy.status()).rejects.toMatchObject(refused);
    await expect(paired.payments.peekOutbox({})).rejects.toMatchObject(refused);
    await expect(paired.payments.reconciliation({})).rejects.toMatchObject(refused);
    // Queued rows carry whole sales of every site.
    await expect(paired.sync.listQueue({})).rejects.toMatchObject(refused);
    await expect(paired.sync.pull({})).rejects.toMatchObject(refused);
    await expect(paired.sync.listConflicts({})).rejects.toMatchObject(refused);
    await expect(paired.sync.peekOutbox({})).rejects.toMatchObject(refused);
    await expect(paired.sync.removeFromQueue({ id: 'any' })).rejects.toMatchObject(refused);
    await expect(paired.sync.retry({ id: 'any' })).rejects.toMatchObject(refused);
    await expect(
      paired.sync.resolve({ id: 'any', resolution: 'remote_wins' })
    ).rejects.toMatchObject(refused);
    await expect(paired.events.listDeliveries({})).rejects.toMatchObject(refused);
    await expect(paired.sync.status()).resolves.toBeDefined();
    await expect(paired.sync.push({})).resolves.toBeDefined();
    const owner = appRouter.createCaller(await makeContext({ siteIdHeader: siteAId }));
    await expect(owner.operations.morningRecap()).resolves.toBeDefined();
    await expect(owner.workforce.payroll.policy.status()).resolves.toBeDefined();
  });

  it('does not let a paired terminal decide an approval of another site', async () => {
    const requestId = nanoid();
    const now = new Date().toISOString();
    getDatabase()
      .insert(managerApprovalRequests)
      .values({
        id: requestId,
        tenantId,
        siteId: siteBId,
        requesterId: userId,
        action: 'cash_drawer_open',
        reason: 'Cambio',
        resourceType: 'cash_drawer',
        summary: { label: 'Caja B1' },
        requestedAt: now,
        expiresAt: now,
      })
      .run();
    const ctx = await makeContext({ deviceIdHeader: pairedDeviceAId, siteIdHeader: siteAId });
    await expect(
      appRouter.createCaller(ctx).managerApprovals.cancel({ requestId })
    ).rejects.toMatchObject({ cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' } });
  });

  it('binds a cashier terminal to a site only with a valid pairing code', async () => {
    const db = getDatabase();
    const cashier = await seedCashier();
    const deviceCount = () => db.select().from(devices).all().length;
    const before = deviceCount();

    await expect(
      cashier.auth.registerDevice({ kind: 'hub_client', name: 'Caja nueva', siteId: siteAId })
    ).rejects.toMatchObject({ cause: { errorCode: 'DEVICE_SITE_AUTHORIZATION_REQUIRED' } });
    await expect(
      cashier.auth.registerDevice({
        kind: 'hub_client',
        name: 'Caja nueva',
        siteId: siteAId,
        pairingCode: 'AAAA-AAAA',
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'AUTHORITY_PAIRING_CODE_INVALID' } });

    const admin = appRouter.createCaller(await makeContext({ siteIdHeader: siteAId }));
    const { code } = await admin.authority.createPairingCode({
      siteId: siteBId,
      expiresInMinutes: 10,
    });
    await expect(
      cashier.auth.registerDevice({
        kind: 'hub_client',
        name: 'Caja nueva',
        siteId: siteAId,
        pairingCode: code,
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' } });
    expect(deviceCount()).toBe(before);

    const registered = await cashier.auth.registerDevice({
      kind: 'hub_client',
      name: 'Caja nueva',
      siteId: siteBId,
      pairingCode: code,
    });
    const again = await cashier.auth.registerDevice({
      kind: 'hub_client',
      name: 'Caja nueva',
      deviceId: registered.deviceId,
      siteId: siteBId,
    });
    expect(again.deviceId).toBe(registered.deviceId);
    await expect(
      cashier.auth.registerDevice({
        kind: 'web',
        name: 'Caja nueva',
        deviceId: registered.deviceId,
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' } });
    const stored = db.select().from(devices).where(eq(devices.id, registered.deviceId)).get();
    expect(stored).toMatchObject({ kind: 'hub_client', pairedSiteId: siteBId });
  });

  it('leaves the hub machine unconfined even though it records a site', async () => {
    const cashier = await seedCashier();
    const hub = await cashier.auth.registerDevice({
      kind: 'desktop',
      name: 'Hub',
      siteId: siteAId,
    });
    const ctx = await makeContext({ deviceIdHeader: hub.deviceId, siteIdHeader: siteBId });
    expect(ctx).toMatchObject({ pairedSiteId: null, siteId: siteBId });
    const caller = appRouter.createCaller(ctx);
    await expect(caller.reports.dayClose.preview({ date: '2026-06-01' })).resolves.toBeDefined();
    expect((await caller.sites.list()).items).toHaveLength(2);
  });

  it('confines transfers and site changes to the paired site', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const order = (fromSiteId: string, toSiteId: string) => ({
      id: nanoid(),
      tenantId,
      fromSiteId,
      toSiteId,
      status: 'in_transit' as const,
      createdBy: userId,
      createdAt: now,
      updatedAt: now,
    });
    const siteC = nanoid();
    const company = db.select().from(companies).where(eq(companies.tenantId, tenantId)).get()!;
    db.insert(sites)
      .values({
        id: siteC,
        tenantId,
        companyId: company.id,
        name: 'Sucursal Sur',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    const outbound = order(siteAId, siteBId);
    const inbound = order(siteBId, siteAId);
    const foreign = order(siteBId, siteC);
    db.insert(transferOrders).values([outbound, inbound, foreign]).run();

    const ctx = await makeContext({ deviceIdHeader: pairedDeviceAId, siteIdHeader: siteAId });
    // Registering moves custody of the terminal to the caller, as sign-in does.
    db.update(devices).set({ activeUserId: userId }).where(eq(devices.id, pairedDeviceAId)).run();
    const caller = () => {
      (ctx.req.headers as Record<string, string>)['x-puntovivo-envelope'] = JSON.stringify({
        operationId: randomUUID(),
        idempotencyKey: randomUUID(),
        clientCreatedAt: new Date().toISOString(),
      });
      return appRouter.createCaller(ctx);
    };
    const refused = { cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' } };
    expect((await caller().transfers.destinations()).map(site => site.id)).toContain(siteC);
    const listed = await caller().transfers.list({});
    expect(listed.items.map(item => item.id).sort()).toEqual([outbound.id, inbound.id].sort());
    await expect(caller().transfers.getById({ id: inbound.id })).resolves.toBeDefined();
    await expect(caller().transfers.getById({ id: foreign.id })).rejects.toMatchObject(refused);
    await expect(caller().transfers.receive({ transferId: outbound.id })).rejects.toMatchObject(
      refused
    );
    await expect(
      caller().transfers.void({ transferId: inbound.id, reason: 'Error de sede' })
    ).rejects.toMatchObject(refused);
    await expect(caller().sites.update({ id: siteBId, name: 'Otra sede' })).rejects.toMatchObject(
      refused
    );
    await expect(caller().sites.delete({ id: siteC })).rejects.toMatchObject(refused);
    expect(
      db.select().from(transferOrders).where(eq(transferOrders.status, 'in_transit')).all()
    ).toHaveLength(3);
  });

  it('reports only its own sales to a paired terminal', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const [sessionA, sessionB] = [siteAId, siteBId].map(
      siteId => db.select().from(cashSessions).where(eq(cashSessions.siteId, siteId)).get()!.id
    );
    const sale = (cashSessionId: string | undefined, total: number) => ({
      id: nanoid(),
      tenantId,
      saleNumber: `ISO-${nanoid(6)}`,
      subtotal: total,
      total,
      status: 'completed' as const,
      paymentStatus: 'paid' as const,
      paymentMethod: 'cash' as const,
      cashSessionId: cashSessionId!,
      createdBy: userId,
      checkoutCompletedAt: now,
      createdAt: now,
      updatedAt: now,
    });
    const own = sale(sessionA, 1_000);
    const other = sale(sessionB, 5_000);
    db.insert(sales).values([own, other]).run();

    const paired = appRouter.createCaller(
      await makeContext({ deviceIdHeader: pairedDeviceAId, siteIdHeader: siteAId })
    );
    const owner = appRouter.createCaller(await makeContext({ siteIdHeader: siteAId }));
    expect((await paired.dashboard.summary()).stats.todayRevenue.value).toBe(1_000);
    expect((await owner.dashboard.summary()).stats.todayRevenue.value).toBe(6_000);
    expect((await paired.sales.summary()).todaySalesTotal).toBe(1_000);
    expect((await owner.sales.summary()).todaySalesTotal).toBe(6_000);
    for (const [caller, revenue] of [
      [paired, 1_000],
      [owner, 6_000],
    ] as const) {
      const today = await caller.operations.today();
      expect(today.sales.total).toBe(revenue);
      const { hourly } = await caller.operations.dayCurve({ date: today.businessDate });
      expect(hourly.reduce((sum, hour) => sum + hour.revenue, 0)).toBe(revenue);
    }
    const listed = await paired.sales.list({ page: 1, perPage: 50 });
    expect(listed.items.map(item => item.id)).toEqual([own.id]);
    expect(listed.totalItems).toBe(1);

    await expect(paired.sales.getById({ id: own.id })).resolves.toMatchObject({ id: own.id });
    await expect(paired.sales.getById({ id: other.id })).rejects.toMatchObject({
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });
    await expect(paired.sales.findByReceipt({ code: other.saleNumber })).rejects.toMatchObject({
      cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' },
    });
    expect(await owner.sales.findByReceipt({ code: other.saleNumber })).toMatchObject({
      id: other.id,
    });
  });

  it('refuses another site by record id and narrows reads that name no site', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const providerId = nanoid();
    db.insert(providers)
      .values({ id: providerId, tenantId, name: 'Proveedor', createdAt: now, updatedAt: now })
      .run();
    const [own, other] = [siteAId, siteBId].map(siteId => ({
      id: nanoid(),
      tenantId,
      purchaseNumber: `ISO-${nanoid(6)}`,
      providerId,
      siteId,
      createdBy: userId,
    }));
    db.insert(purchases).values([own!, other!]).run();

    const ctx = await makeContext({ deviceIdHeader: pairedDeviceAId, siteIdHeader: siteAId });
    const paired = appRouter.createCaller(ctx);
    const refused = { cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' } };
    const listed = await paired.purchases.list({ page: 1, perPage: 50 });
    expect(listed.items.map(item => item.id)).toEqual([own!.id]);
    await expect(paired.purchases.getById({ id: own!.id })).resolves.toBeDefined();
    await expect(paired.purchases.getById({ id: other!.id })).rejects.toMatchObject(refused);
    await expect(
      paired.purchases.returnPurchase({ id: other!.id, items: [], reason: 'Error' } as never)
    ).rejects.toMatchObject(refused);

    const ownNumbering = db
      .select()
      .from(sequentials)
      .where(eq(sequentials.siteId, siteAId))
      .get()!;
    db.insert(sequentials)
      .values({ ...ownNumbering, id: nanoid(), siteId: siteBId })
      .run();
    const numbering = await paired.sequentials.list({});
    expect(new Set(numbering.items.map(item => item.siteId))).toEqual(new Set([siteAId]));
  });

  it('declares only procedures that exist and accept the input it reads', () => {
    const procedures = (
      appRouter as unknown as {
        _def: { procedures: Record<string, { _def: { inputs: InputSchema[] } }> };
      }
    )._def.procedures;
    for (const path of PAIRED_SITE_PROCEDURES) {
      expect(procedures[path], path).toBeDefined();
      const filled = withPairedSiteFilter(path, undefined, siteAId);
      if (filled) {
        const accepted = procedures[path]!._def.inputs.some(
          input => siteIdField(input)?.safeParse(filled.siteId).success
        );
        expect(accepted, `${path} drops siteId`).toBe(true);
      }
    }
  });

  it('forces a decision for every procedure that takes a record id without a site', () => {
    // Shared by every site of the business, or checked in the router itself.
    const wholeRouters =
      /^(auth|companies|countries|identificationTypes|personTypes|regimeTypes|clientTypes|commercialActivities|departments|cities|logos|providers|units|vatRates|categories|products|customers|locations|sites|sync|quotations|receiptTemplates|auditLogs|users|ai|fiscalSettings|modules|registerZones|events|authority|paymentSettings|whatsNew|operations|managerApprovals|transfers|reports\.fiscal|workforce\.(shiftSwaps|availability|payroll))\./;
    const single = new Set([
      'externalOrders.receive',
      'pharmacy.affectedSales',
      'pharmacy.approveEvidence',
      'pharmacy.closeRecall',
      'pharmacy.getRecall',
      'pharmacy.removeCustomerAllergy',
      'pharmacy.revokeEvidence',
    ]);
    const { procedures } = (
      appRouter as unknown as {
        _def: { procedures: Record<string, { _def: { inputs: Array<{ shape?: object }> } }> };
      }
    )._def;
    const undecided = Object.entries(procedures).flatMap(([path, procedure]) => {
      const keys = procedure._def.inputs.flatMap(input => Object.keys(input?.shape ?? {}));
      const takesRecord = keys.some(
        key =>
          /^id$|Id$/.test(key) &&
          !/^(customer|product|category|unit|user|provider|employee|toCashier)Id$/.test(key)
      );
      const decided =
        keys.includes('siteId') ||
        PAIRED_SITE_PROCEDURES.includes(path) ||
        wholeRouters.test(path) ||
        single.has(path);
      return takesRecord && !decided ? [path] : [];
    });
    expect(undecided).toEqual([]);
  });

  it('forces a decision for every read that may omit its site', () => {
    const { procedures } = (
      appRouter as unknown as {
        _def: {
          procedures: Record<string, { _def: { type: string; inputs: InputSchema[] } }>;
        };
      }
    )._def;
    const undecided = Object.entries(procedures).flatMap(([path, { _def }]) => {
      const mayOmit = _def.inputs.some(input => siteIdField(input)?.safeParse(undefined).success);
      const decided =
        withPairedSiteFilter(path, undefined, siteAId) !== null ||
        isBusinessWideProcedure(path) ||
        SITE_OPTIONAL_BY_DESIGN.includes(path);
      return _def.type === 'query' && mayOmit && !decided ? [path] : [];
    });
    expect(undecided).toEqual([]);
  });

  it('refuses charges, numbering ranges and nested sites of another site', async () => {
    const db = getDatabase();
    const ctx = await makeContext({ deviceIdHeader: pairedDeviceAId, siteIdHeader: siteAId });
    const paired = appRouter.createCaller(ctx);
    const refused = { cause: { errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' } };
    const chargeId = nanoid();
    db.insert(paymentOutbox)
      .values({
        id: chargeId,
        tenantId,
        railId: 'nequi',
        amount: 1_000,
        reference: `ISO-${chargeId}`,
        payload: { siteId: siteBId },
      })
      .run();
    await expect(paired.payments.cancelWalletCharge({ chargeId })).rejects.toMatchObject(refused);

    const rangeId = nanoid();
    db.insert(fiscalNumberingResolutions)
      .values({
        id: rangeId,
        tenantId,
        siteId: siteBId,
        kind: 'DEE',
        resolutionNumber: '18760000001',
        prefix: 'ISO',
        fromNumber: 1,
        toNumber: 100,
        currentNumber: 0,
        validFrom: '2026-01-01',
        validUntil: '2027-01-01',
      })
      .run();
    // The schema trims the id, so the guard has to do it too.
    await expect(
      paired.fiscalNumbering.retire({ id: ` ${rangeId} `, reason: 'Wrong site' })
    ).rejects.toMatchObject(refused);
    await expect(
      paired.workforce.contracts.create({ terms: { siteId: siteBId } } as never)
    ).rejects.toMatchObject(refused);
  });

  it('keeps the pairing of a revoked terminal until an administrator signs in on it', async () => {
    const db = getDatabase();
    const cashier = await seedCashier();
    const now = new Date().toISOString();
    const revoked = nanoid();
    db.insert(devices)
      .values({
        id: revoked,
        tenantId,
        kind: 'hub_client',
        name: 'Caja revocada',
        registeredByUserId: userId,
        authorityRole: 'hub_client',
        pairedSiteId: siteAId,
        isActive: false,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    for (const kind of ['hub_client', 'web'] as const) {
      await expect(
        cashier.auth.registerDevice({ kind, name: 'Caja revocada', deviceId: revoked })
      ).rejects.toMatchObject({ cause: { errorCode: 'DEVICE_SITE_AUTHORIZATION_REQUIRED' } });
    }
    const admin = appRouter.createCaller(await makeContext({ siteIdHeader: siteAId }));
    const renewed = await admin.auth.registerDevice({
      kind: 'hub_client',
      name: 'Caja revocada',
      deviceId: revoked,
    });
    expect(renewed.deviceId).not.toBe(revoked);
    expect(
      db.select().from(devices).where(eq(devices.id, renewed.deviceId)).get()?.pairedSiteId
    ).toBe(siteAId);
  });

  it('frees a terminal it refuses so the administrator can take it', async () => {
    const db = getDatabase();
    const cashier = await seedCashier();
    const till = { deviceId: seedUnpairedTill() };
    const binding = {
      kind: 'hub_client' as const,
      name: 'Caja sin sede',
      deviceId: till.deviceId,
      siteId: siteAId,
    };
    await expect(cashier.auth.registerDevice(binding)).rejects.toMatchObject({
      cause: { errorCode: 'DEVICE_SITE_AUTHORIZATION_REQUIRED' },
    });
    const stored = () => db.select().from(devices).where(eq(devices.id, till.deviceId)).get();
    expect(stored()).toMatchObject({ activeUserId: null, pairedSiteId: null });
    const admin = appRouter.createCaller(await makeContext({ siteIdHeader: siteAId }));
    await expect(admin.auth.registerDevice(binding)).resolves.toMatchObject({
      deviceId: till.deviceId,
    });
    expect(stored()).toMatchObject({ activeUserId: userId, pairedSiteId: siteAId });
  });

  it('does not let a cashier bind a terminal through a site recorded under another kind', async () => {
    const cashier = await seedCashier();
    const hub = await cashier.auth.registerDevice({
      kind: 'desktop',
      name: 'Equipo',
      siteId: siteBId,
    });
    await expect(
      cashier.auth.registerDevice({ kind: 'hub_client', name: 'Equipo', deviceId: hub.deviceId })
    ).rejects.toMatchObject({ cause: { errorCode: 'DEVICE_SITE_AUTHORIZATION_REQUIRED' } });
    const ctx = await makeContext({ deviceIdHeader: hub.deviceId, siteIdHeader: siteAId });
    expect(ctx.pairedSiteId).toBeNull();
  });

  it('lets a paired terminal close the day when the business has a single site', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const deviceId = nanoid();
    db.insert(devices)
      .values({
        id: deviceId,
        tenantId: singleSiteTenantId,
        kind: 'hub_client',
        name: 'Caja única',
        registeredByUserId: singleSiteUserId,
        authorityRole: 'hub_client',
        pairedSiteId: singleSiteId,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    const owner = db.select().from(users).where(eq(users.id, singleSiteUserId)).get()!;
    const ctx = await makeContext({
      forTenantId: singleSiteTenantId,
      forUserId: singleSiteUserId,
      forEmail: owner.email,
      forSessionVersion: owner.sessionVersion,
      deviceIdHeader: deviceId,
    });
    expect(ctx.pairedSiteId).toBe(singleSiteId);
    await expect(
      appRouter.createCaller(ctx).reports.dayClose.preview({ date: '2026-06-01' })
    ).resolves.toBeDefined();
  });

  it('refuses a pairing code whose site was deactivated after it was issued', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const company = db.select().from(companies).where(eq(companies.tenantId, tenantId)).get()!;
    const closing = nanoid();
    db.insert(sites)
      .values({
        id: closing,
        tenantId,
        companyId: company.id,
        name: 'Sede por cerrar',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    const admin = appRouter.createCaller(await makeContext({ siteIdHeader: siteAId }));
    const { code } = await admin.authority.createPairingCode({
      siteId: closing,
      expiresInMinutes: 10,
    });
    db.update(sites).set({ isActive: false }).where(eq(sites.id, closing)).run();
    const cashier = await seedCashier();
    await expect(
      cashier.auth.registerDevice({ kind: 'hub_client', name: 'Caja', pairingCode: code })
    ).rejects.toMatchObject({ cause: { errorCode: 'AUTHORITY_SITE_NOT_FOUND' } });
  });

  it('sends a sale event only to unconfined streams and to its own site', () => {
    const manager = new SseManager();
    const received = new Map<string, string>();
    const connect = (id: string, pairedSiteId: string | null) => {
      received.set(id, '');
      manager.addClient({
        id,
        reply: {
          raw: {
            write: (chunk: string) => {
              received.set(id, received.get(id)! + chunk);
              return true;
            },
            on: () => undefined,
            once: () => undefined,
          },
        } as never,
        collections: ['sales'],
        tenantId,
        pairedSiteId,
        connectedAt: new Date(),
      });
    };
    connect('owner', null);
    connect('site-a', siteAId);
    connect('site-b', siteBId);
    manager.broadcast('sales.completed', { saleId: 'sale-a' }, tenantId, { siteId: siteAId });

    expect(received.get('owner')).toContain('sale-a');
    expect(received.get('site-a')).toContain('sale-a');
    expect(received.get('site-b')).not.toContain('sale-a');
    expect(received.get('owner')).not.toContain(siteAId);
  });

  it('restringe productSerials.markDefective y enmascara eventos de otra sede para terminales emparejadas', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const baseUnit = db
      .select()
      .from(units)
      .where(and(eq(units.tenantId, tenantId), eq(units.abbreviation, 'UND')))
      .get()!;
    const providerId = nanoid();
    db.insert(providers)
      .values({
        id: providerId,
        tenantId,
        name: 'Proveedor Sede Norte',
        createdAt: now,
        updatedAt: now,
      })
      .run();
    const hasSiteBPurchaseSeq = db
      .select()
      .from(sequentials)
      .where(
        and(
          eq(sequentials.tenantId, tenantId),
          eq(sequentials.siteId, siteBId),
          eq(sequentials.documentType, 'purchase')
        )
      )
      .get();
    if (!hasSiteBPurchaseSeq) {
      db.insert(sequentials)
        .values({
          id: nanoid(),
          tenantId,
          siteId: siteBId,
          documentType: 'purchase',
          prefix: 'CMP-NORTE-',
          currentValue: 0,
          createdAt: now,
          updatedAt: now,
        })
        .run();
    }

    const adminSiteBCtx = await makeContext({
      siteIdHeader: siteBId,
      deviceIdHeader: unpairedDeviceId,
    });
    const adminSiteB = appRouter.createCaller(adminSiteBCtx);
    const product = await adminSiteB.products.create({
      name: 'Equipo serializado sucursal norte',
      sku: `SER-NORTE-${nanoid(6)}`,
      cost: 120,
      initialCost: 120,
      price: 200,
      price2: 200,
      price3: 200,
      tracksSerials: true,
      unitAssignments: [{ unitId: baseUnit.id, equivalence: 1, price: 200, isBase: true }],
    });
    const purchaseCtx = await makeContext({
      siteIdHeader: siteBId,
      deviceIdHeader: unpairedDeviceId,
    });
    (purchaseCtx.req.headers as Record<string, string>)['x-puntovivo-envelope'] = JSON.stringify({
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    });
    const purchase = await appRouter.createCaller(purchaseCtx).purchases.create({
      providerId,
      items: [
        {
          productId: product.id,
          unitId: baseUnit.id,
          quantity: 1,
          costPerUnit: 120,
          serialNumbers: ['Norte-Serie-Uno'],
        },
      ],
    });
    const serialId = purchase.items[0]!.serials[0]!.id;

    const pairedSiteACtx = await makeContext({
      siteIdHeader: siteAId,
      deviceIdHeader: pairedDeviceAId,
    });
    (pairedSiteACtx.req.headers as Record<string, string>)['x-puntovivo-envelope'] = JSON.stringify(
      {
        operationId: randomUUID(),
        idempotencyKey: randomUUID(),
        clientCreatedAt: new Date().toISOString(),
      }
    );
    const pairedSiteA = appRouter.createCaller(pairedSiteACtx);

    // Terminal emparejada en sede A no puede marcar defectuosa una serie de sede B
    await expect(
      pairedSiteA.productSerials.markDefective({
        serialId,
        reason: 'Intento desde otra sede',
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });

    // Serie inexistente sigue devolviendo PRODUCT_SERIAL_NOT_FOUND
    const pairedSiteAMissingCtx = await makeContext({
      siteIdHeader: siteAId,
      deviceIdHeader: pairedDeviceAId,
    });
    (pairedSiteAMissingCtx.req.headers as Record<string, string>)['x-puntovivo-envelope'] =
      JSON.stringify({
        operationId: randomUUID(),
        idempotencyKey: randomUUID(),
        clientCreatedAt: new Date().toISOString(),
      });
    await expect(
      appRouter.createCaller(pairedSiteAMissingCtx).productSerials.markDefective({
        serialId: 'serial-inexistente-id',
        reason: 'Serie que no existe',
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'PRODUCT_SERIAL_NOT_FOUND' } });

    // Lookup desde terminal emparejada en sede A enmascara compra, motivo, costo y actor de sede B
    const lookup = await pairedSiteA.productSerials.lookup({ serialNumber: 'Norte-Serie-Uno' });
    expect(lookup.items).toHaveLength(1);
    const entry = lookup.items[0]!;
    expect(entry.canMarkDefective).toBe(false);
    expect(entry.events.length).toBeGreaterThanOrEqual(1);
    for (const event of entry.events) {
      expect(event.unitCost).toBeNull();
      expect(event.purchaseId).toBeNull();
      expect(event.purchaseNumber).toBeNull();
      expect(event.reason).toBeNull();
      expect(event.actorId).toBeNull();
      expect(event.actorName).toBeNull();
    }
    expect(JSON.stringify(lookup)).not.toContain(purchase.purchaseNumber);
  });
});
