import { randomUUID } from 'node:crypto';

import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, eq, inArray } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase, type DatabaseInstance } from '../db/index.js';
import { rawSqliteClient } from '../db/raw-client.js';
import { __withExpectedTestLogs } from '../logging/logger.js';
import {
  auditLogs,
  companies,
  idempotencyKeys,
  initialInventory,
  inventoryBalances,
  inventoryCountLines,
  inventoryCountSessions,
  inventoryMovements,
  products,
  providers,
  sites,
  syncOutbox,
  tenants,
  unitXProduct,
  units,
  users,
} from '../db/schema.js';
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import { applyInventoryBalanceDelta } from '../services/inventory-balances.js';
import { appRouter } from '../trpc/router.js';
import { freshCriticalContext, makeFreshContextFactory } from './utils/criticalCommandFixture.js';

let server: PuntovivoServer;
let db: DatabaseInstance;
let tenantId: string;
let userId: string;
let siteId: string;
let secondSiteId: string;
let unitId: string;
let deviceId: string;
let secondDeviceId: string;
let fresh: ReturnType<typeof makeFreshContextFactory>;
let skuSequence = 0;

interface SeedProductOptions {
  name?: string;
  onHand?: number;
  reserved?: number;
  minStock?: number;
  targetSiteId?: string;
  tracksStock?: boolean;
  tracksLots?: boolean;
  tracksSerials?: boolean;
  catalogType?: 'standard' | 'variant_parent' | 'variant';
  variantParentId?: string | null;
}

async function seedProduct(options: SeedProductOptions = {}) {
  skuSequence += 1;
  const id = nanoid();
  const now = new Date().toISOString();
  const sku = `COUNT-${String(skuSequence).padStart(3, '0')}`;
  await db.insert(products).values({
    id,
    tenantId,
    name: options.name ?? `Count product ${skuSequence}`,
    sku,
    price: 12,
    price2: 12,
    price3: 12,
    cost: 4,
    initialCost: 4,
    minStock: options.minStock ?? 0,
    taxRate: 0,
    tracksStock: options.tracksStock ?? true,
    tracksLots: options.tracksLots ?? false,
    tracksSerials: options.tracksSerials ?? false,
    catalogType: options.catalogType ?? 'standard',
    variantParentId: options.variantParentId ?? null,
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });
  await db.insert(unitXProduct).values({
    id: nanoid(),
    productId: id,
    unitId,
    equivalence: 1,
    price: 12,
    isBase: true,
    createdAt: now,
    updatedAt: now,
  });
  if (options.onHand !== undefined) {
    await db.insert(inventoryBalances).values({
      id: nanoid(),
      tenantId,
      siteId: options.targetSiteId ?? siteId,
      productId: id,
      onHand: options.onHand,
      reserved: options.reserved ?? 0,
      syncStatus: 'synced',
      syncVersion: 1,
      createdAt: now,
      updatedAt: now,
    });
  }
  return { id, sku };
}

function caller() {
  return appRouter.createCaller(fresh());
}

describe('blind inventory counts and retail replenishment', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    db = getDatabase();
    const admin = await db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
    if (!admin) throw new Error('Expected seeded admin user');
    tenantId = admin.tenantId;
    userId = admin.id;

    const primarySite = await db
      .select()
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get();
    const company = await db.select().from(companies).where(eq(companies.tenantId, tenantId)).get();
    const baseUnit = (await db.select().from(units).where(eq(units.tenantId, tenantId)).all()).find(
      row => row.abbreviation === 'UND'
    );
    if (!primarySite || !company || !baseUnit) {
      throw new Error('Expected seeded site, company, and base unit');
    }
    siteId = primarySite.id;
    unitId = baseUnit.id;
    secondSiteId = nanoid();
    const now = new Date().toISOString();
    await db.insert(sites).values({
      id: secondSiteId,
      tenantId,
      companyId: company.id,
      name: 'Count test branch',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });

    deviceId = (
      await registerDeviceService(db, {
        tenantId,
        userId,
        kind: 'web',
        name: 'inventory-counts.test.primary',
      })
    ).deviceId;
    secondDeviceId = (
      await registerDeviceService(db, {
        tenantId,
        userId,
        kind: 'web',
        name: 'inventory-counts.test.secondary',
      })
    ).deviceId;
    fresh = makeFreshContextFactory({
      db,
      serverApp: server.app,
      tenantId,
      userId,
      email: admin.email,
      defaultRole: 'manager',
      siteId,
      deviceId,
    });
  });

  afterAll(async () => {
    await server.close();
  });

  it('keeps the snapshot blind, supports partial progress, and approves exactly once', async () => {
    const first = await seedProduct({ name: 'Blind apples', onHand: 10 });
    const second = await seedProduct({ name: 'Blind tea', onHand: 5 });

    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [first.id, second.id],
      notes: 'Morning blind count',
    });
    expect(created).toMatchObject({ status: 'counting', isBlind: true, version: 0 });
    expect(created.lines).toHaveLength(2);
    expect(created.lines.every(line => line.expectedQuantity === null)).toBe(true);
    expect(created.lines.every(line => line.discrepancy === null)).toBe(true);
    expect(created.lines.every(line => line.unitCostSnapshot === null)).toBe(true);

    // The picker that feeds the count dialog must not carry stock either. It
    // used to reuse listBalancesBySite, so onHand and reserved landed in the
    // counter's tRPC cache — readable in devtools — while the UI told them the
    // expected quantity was server-redacted.
    const picker = await caller().inventory.listCountableProducts({ siteId });
    expect(picker.items.length).toBeGreaterThan(0);
    for (const item of picker.items) {
      expect(item).toHaveProperty('productName');
      expect(item).not.toHaveProperty('onHand');
      expect(item).not.toHaveProperty('reserved');
      expect(item).not.toHaveProperty('minStock');
    }

    // The read model redacts the blind figure, but the sync outbox is a
    // SECOND way to read it: sync.listQueue is manager-accessible and returns
    // each row's payload verbatim. A blind count whose answer sits in a
    // manager-readable queue is not blind.
    const queuedAtCreate = await getDatabase()
      .select({ payload: syncOutbox.payload })
      .from(syncOutbox)
      .where(
        and(
          eq(syncOutbox.tenantId, tenantId),
          eq(syncOutbox.entityType, 'inventory_count_lines'),
          eq(syncOutbox.operation, 'create')
        )
      )
      .all();
    expect(queuedAtCreate.length).toBeGreaterThan(0);
    for (const row of queuedAtCreate) {
      expect(JSON.stringify(row.payload)).not.toMatch(/expectedQuantity/);
    }

    const firstLine = created.lines.find(line => line.productId === first.id)!;
    const secondLine = created.lines.find(line => line.productId === second.id)!;
    const partiallySaved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: [{ lineId: firstLine.id, countedQuantity: 8, version: firstLine.version }],
    });
    expect(partiallySaved).toMatchObject({ status: 'counting', version: 1, countedLineCount: 1 });
    expect(partiallySaved.lines.find(line => line.id === firstLine.id)?.countedQuantity).toBe(8);
    expect(
      partiallySaved.lines.find(line => line.id === firstLine.id)?.expectedQuantity
    ).toBeNull();

    await expect(
      caller().inventory.submitCountSession({
        id: partiallySaved.id,
        version: partiallySaved.version,
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'INVENTORY_COUNT_INCOMPLETE' } });
    const afterIncomplete = await caller().inventory.getCountSession({ id: created.id });
    expect(afterIncomplete).toMatchObject({ status: 'counting', version: 1 });

    const completed = await caller().inventory.saveCountSession({
      id: created.id,
      version: afterIncomplete.version,
      lines: [{ lineId: secondLine.id, countedQuantity: 5, version: secondLine.version }],
    });
    const submitted = await caller().inventory.submitCountSession({
      id: created.id,
      version: completed.version,
    });
    expect(submitted).toMatchObject({ status: 'submitted', version: 3, discrepancyLineCount: 1 });
    expect(submitted.lines.find(line => line.productId === first.id)).toMatchObject({
      expectedQuantity: 10,
      countedQuantity: 8,
      discrepancy: -2,
      unitCostSnapshot: 4,
    });
    expect(submitted.lines.find(line => line.productId === second.id)).toMatchObject({
      expectedQuantity: 5,
      countedQuantity: 5,
      discrepancy: 0,
    });

    const approveEnvelope = {
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    };
    const approveContext = () => fresh({ envelope: approveEnvelope });
    const approved = await appRouter.createCaller(approveContext()).inventory.approveCountSession({
      id: created.id,
      version: submitted.version,
    });
    const replayed = await appRouter.createCaller(approveContext()).inventory.approveCountSession({
      id: created.id,
      version: submitted.version,
    });
    expect(replayed).toEqual(approved);
    expect(approved).toMatchObject({ status: 'approved', version: 4 });

    const balances = await db
      .select({ productId: inventoryBalances.productId, onHand: inventoryBalances.onHand })
      .from(inventoryBalances)
      .where(
        and(
          eq(inventoryBalances.tenantId, tenantId),
          eq(inventoryBalances.siteId, siteId),
          inArray(inventoryBalances.productId, [first.id, second.id])
        )
      )
      .all();
    expect(new Map(balances.map(row => [row.productId, row.onHand]))).toEqual(
      new Map([
        [first.id, 8],
        [second.id, 5],
      ])
    );

    const countEntries = await db
      .select()
      .from(initialInventory)
      .where(
        and(
          eq(initialInventory.tenantId, tenantId),
          eq(initialInventory.siteId, siteId),
          inArray(initialInventory.productId, [first.id, second.id]),
          eq(initialInventory.mode, 'physical')
        )
      )
      .all();
    expect(countEntries).toHaveLength(2);
    expect(countEntries.find(row => row.productId === first.id)).toMatchObject({
      previousStock: 10,
      newStock: 8,
      normalizedQuantity: 8,
    });
    expect(
      await db
        .select()
        .from(inventoryMovements)
        .where(eq(inventoryMovements.reference, `inventory-count:${created.id}`))
        .all()
    ).toEqual([
      expect.objectContaining({
        tenantId,
        siteId,
        productId: first.id,
        type: 'adjustment',
        quantity: 2,
        previousStock: 10,
        newStock: 8,
      }),
    ]);

    const actions = await db
      .select({ action: auditLogs.action })
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.resourceType, 'inventory_count_session'),
          eq(auditLogs.resourceId, created.id)
        )
      )
      .all();
    expect(actions.map(row => row.action)).toEqual(
      expect.arrayContaining([
        'inventory.count.create',
        'inventory.count.save',
        'inventory.count.submit',
        'inventory.count.approve',
      ])
    );
    expect(actions.filter(row => row.action === 'inventory.count.approve')).toHaveLength(1);
    expect(
      await db
        .select({ status: idempotencyKeys.status })
        .from(idempotencyKeys)
        .where(eq(idempotencyKeys.idempotencyKey, approveEnvelope.idempotencyKey))
        .get()
    ).toEqual({ status: 'succeeded' });

    const storedLines = await db
      .select({ syncVersion: inventoryCountLines.syncVersion })
      .from(inventoryCountLines)
      .where(eq(inventoryCountLines.sessionId, created.id))
      .all();
    expect(storedLines.every(line => line.syncVersion === 4)).toBe(true);
    expect(
      await db
        .select()
        .from(syncOutbox)
        .where(
          and(
            eq(syncOutbox.tenantId, tenantId),
            eq(syncOutbox.entityType, 'inventory_count_sessions'),
            eq(syncOutbox.entityId, created.id)
          )
        )
        .all()
    ).toHaveLength(5);
  });

  it('reconciles a negative book balance to a non-negative physical count', async () => {
    const product = await seedProduct({ name: 'Historical stock shortfall', onHand: -2 });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [product.id],
    });
    expect(created.lines[0]?.expectedQuantity).toBeNull();

    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: [
        {
          lineId: created.lines[0]!.id,
          countedQuantity: 3,
          version: created.lines[0]!.version,
        },
      ],
    });
    const submitted = await caller().inventory.submitCountSession({
      id: saved.id,
      version: saved.version,
    });
    expect(submitted.lines[0]).toMatchObject({
      expectedQuantity: -2,
      countedQuantity: 3,
      discrepancy: 5,
    });

    const approved = await caller().inventory.approveCountSession({
      id: submitted.id,
      version: submitted.version,
    });
    expect(approved.status).toBe('approved');
    expect(
      await db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, product.id)
          )
        )
        .get()
    ).toEqual({ onHand: 3 });
  });

  it.each(['catalog cost', 'other-site activity'] as const)(
    'aprueba el conteo usando valoración en vivo aunque cambie la base global en otra sede (%s)',
    async change => {
      const product = await seedProduct({ onHand: 3.001 });
      db.insert(inventoryBalances)
        .values({ id: nanoid(), tenantId, siteId: secondSiteId, productId: product.id, onHand: 2 })
        .run();
      const created = await caller().inventory.createCountSession({
        siteId,
        productIds: [product.id],
      });
      const saved = await caller().inventory.saveCountSession({
        id: created.id,
        version: created.version,
        lines: [
          { lineId: created.lines[0]!.id, version: created.lines[0]!.version, countedQuantity: 2 },
        ],
      });
      const submitted = await caller().inventory.submitCountSession({
        id: saved.id,
        version: saved.version,
      });
      if (change === 'catalog cost') {
        const row = db.select().from(products).where(eq(products.id, product.id)).get()!;
        await caller().products.update({ id: product.id, version: row.version, cost: 6 });
      } else {
        db.transaction(tx =>
          applyInventoryBalanceDelta(tx as unknown as DatabaseInstance, {
            tenantId,
            siteId: secondSiteId,
            productId: product.id,
            delta: -1,
          })
        );
      }
      const approved = await caller().inventory.approveCountSession({
        id: submitted.id,
        version: submitted.version,
      });
      expect(approved.status).toBe('approved');
      expect(approved.lines[0]?.status).toBe('approved');
      const siteBalance = db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, product.id)
          )
        )
        .get();
      const secondBalance = db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, secondSiteId),
            eq(inventoryBalances.productId, product.id)
          )
        )
        .get();
      expect(siteBalance?.onHand).toBe(2);
      const expectedTotal = change === 'catalog cost' ? 4 : 3;
      expect((siteBalance?.onHand ?? 0) + (secondBalance?.onHand ?? 0)).toBe(expectedTotal);
      const prodAfter = db.select().from(products).where(eq(products.id, product.id)).get()!;
      expect(prodAfter.valuationQuantity).toBe(expectedTotal);
      expect(
        db
          .select()
          .from(inventoryMovements)
          .where(
            and(
              eq(inventoryMovements.tenantId, tenantId),
              eq(inventoryMovements.reference, `inventory-count:${submitted.id}`)
            )
          )
          .all()
      ).toHaveLength(1);
    }
  );

  it.each(['valuation mismatch', 'missing legacy basis'] as const)(
    'devuelve a reconteo una línea con valoración global corrupta o sin base (%s)',
    async corruption => {
      const product = await seedProduct({ onHand: 3.001 });
      const created = await caller().inventory.createCountSession({
        siteId,
        productIds: [product.id],
      });
      expect(JSON.stringify(created)).not.toContain('expectedInventoryValueCents');
      const saved = await caller().inventory.saveCountSession({
        id: created.id,
        version: created.version,
        lines: [
          { lineId: created.lines[0]!.id, version: created.lines[0]!.version, countedQuantity: 2 },
        ],
      });
      const submitted = await caller().inventory.submitCountSession({
        id: saved.id,
        version: saved.version,
      });
      if (corruption === 'valuation mismatch')
        db.update(products)
          .set({ inventoryValueCents: 1200, cogsValueCents: 1200, valuationQuantity: 9 })
          .where(eq(products.id, product.id))
          .run();
      else
        db.update(inventoryCountLines)
          .set({
            expectedValuationVersion: null,
            expectedValuationQuantity: null,
            expectedInventoryValueCents: null,
            expectedCogsValueCents: null,
            cogsUnitCostSnapshot: null,
          })
          .where(eq(inventoryCountLines.id, created.lines[0]!.id))
          .run();
      const returned = await caller().inventory.approveCountSession({
        id: submitted.id,
        version: submitted.version,
      });
      expect(returned).toMatchObject({
        status: 'counting',
        approvedLineCount: 0,
        recountLineCount: 1,
      });
      expect(returned.lines[0]).toMatchObject({
        status: 'recount_required',
        recountReasonCode: 'INVENTORY_COUNT_VALUE_CHANGED',
        countedQuantity: null,
        expectedQuantity: null,
      });
      expect(
        db.select().from(inventoryBalances).where(eq(inventoryBalances.productId, product.id)).get()
          ?.onHand
      ).toBe(3.001);
    }
  );

  it('does not invalidate or revalue a count for a name-only edit and sync acknowledgement', async () => {
    const product = await seedProduct({ onHand: 3.001 });
    db.update(products)
      .set({
        initialCost: 0.33,
        cost: 0.5,
        inventoryValueCents: 100,
        cogsValueCents: 150,
        valuationQuantity: 3.001,
      })
      .where(eq(products.id, product.id))
      .run();
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [product.id],
    });
    const row = db.select().from(products).where(eq(products.id, product.id)).get()!;
    await caller().products.update({
      id: product.id,
      version: row.version,
      name: 'Same carrying basis',
    });
    db.update(products)
      .set({ syncStatus: 'synced', syncVersion: (row.syncVersion ?? 0) + 1 })
      .where(eq(products.id, product.id))
      .run();
    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: [
        { lineId: created.lines[0]!.id, version: created.lines[0]!.version, countedQuantity: 2 },
      ],
    });
    const submitted = await caller().inventory.submitCountSession({
      id: saved.id,
      version: saved.version,
    });
    await caller().inventory.approveCountSession({ id: submitted.id, version: submitted.version });
    expect(db.select().from(products).where(eq(products.id, product.id)).get()).toMatchObject({
      inventoryValueCents: 67,
      cogsValueCents: 100,
      valuationQuantity: 2,
    });
    expect(
      db
        .select()
        .from(inventoryMovements)
        .where(
          and(
            eq(inventoryMovements.tenantId, tenantId),
            eq(inventoryMovements.reference, `inventory-count:${submitted.id}`)
          )
        )
        .get()
    ).toMatchObject({ inventoryValueDeltaCents: -33, cogsValueDeltaCents: -50 });
  });

  it('removes finer-than-count precision without leaving a stock residual', async () => {
    const product = await seedProduct({ name: 'Imported precision residual', onHand: 1.2344 });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [product.id],
    });
    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: [
        {
          lineId: created.lines[0]!.id,
          countedQuantity: 1,
          version: created.lines[0]!.version,
        },
      ],
    });
    const submitted = await caller().inventory.submitCountSession({
      id: saved.id,
      version: saved.version,
    });
    expect(submitted.lines[0]).toMatchObject({
      expectedQuantity: 1.2344,
      countedQuantity: 1,
      discrepancy: expect.closeTo(-0.2344),
    });

    await caller().inventory.approveCountSession({
      id: submitted.id,
      version: submitted.version,
    });
    expect(
      await db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, product.id)
          )
        )
        .get()
    ).toEqual({ onHand: 1 });
  });

  it('rejects approval when site stock changed and leaves the count unapplied', async () => {
    const product = await seedProduct({ name: 'Concurrent stock', onHand: 4 });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [product.id],
    });
    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: [{ lineId: created.lines[0]!.id, countedQuantity: 3, version: 0 }],
    });
    const submitted = await caller().inventory.submitCountSession({
      id: created.id,
      version: saved.version,
    });

    await db
      .update(inventoryBalances)
      .set({ onHand: 5, updatedAt: new Date().toISOString() })
      .where(
        and(
          eq(inventoryBalances.tenantId, tenantId),
          eq(inventoryBalances.siteId, siteId),
          eq(inventoryBalances.productId, product.id)
        )
      );

    const returned = await caller().inventory.approveCountSession({
      id: created.id,
      version: submitted.version,
    });
    expect(returned).toMatchObject({
      status: 'counting',
      approvedLineCount: 0,
      recountLineCount: 1,
    });
    expect(returned.lines[0]).toMatchObject({
      status: 'recount_required',
      recountReasonCode: 'INVENTORY_COUNT_BALANCE_CHANGED',
      countedQuantity: null,
      expectedQuantity: null,
    });
    expect(
      await db
        .select()
        .from(initialInventory)
        .where(
          and(eq(initialInventory.productId, product.id), eq(initialInventory.mode, 'physical'))
        )
        .all()
    ).toHaveLength(0);
    expect(
      await db
        .select()
        .from(inventoryMovements)
        .where(eq(inventoryMovements.reference, `inventory-count:${created.id}`))
        .all()
    ).toHaveLength(0);
  });

  it('devuelve a reconteo una actividad con saldo neto cero ocurrida mientras se contaba', async () => {
    const product = await seedProduct({ name: 'Net-zero activity item', onHand: 5 });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [product.id],
    });
    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: [
        {
          lineId: created.lines[0]!.id,
          countedQuantity: 5,
          version: created.lines[0]!.version,
        },
      ],
    });
    const submitted = await caller().inventory.submitCountSession({
      id: saved.id,
      version: saved.version,
    });

    applyInventoryBalanceDelta(db, {
      tenantId,
      siteId,
      productId: product.id,
      delta: -1,
    });
    applyInventoryBalanceDelta(db, {
      tenantId,
      siteId,
      productId: product.id,
      delta: 1,
    });

    expect(
      await db
        .select({ onHand: inventoryBalances.onHand, version: inventoryBalances.version })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, product.id)
          )
        )
        .get()
    ).toEqual({ onHand: 5, version: 2 });
    const returned = await caller().inventory.approveCountSession({
      id: submitted.id,
      version: submitted.version,
    });
    expect(returned).toMatchObject({
      status: 'counting',
      approvedLineCount: 0,
      recountLineCount: 1,
    });
    expect(returned.lines[0]).toMatchObject({
      status: 'recount_required',
      recountReasonCode: 'INVENTORY_COUNT_BALANCE_CHANGED',
    });
  });

  it('devuelve a reconteo cuando cambia la unidad base del producto contado', async () => {
    const product = await seedProduct({ name: 'Unit drift item', onHand: 4 });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [product.id],
    });
    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: [
        {
          lineId: created.lines[0]!.id,
          countedQuantity: 3,
          version: created.lines[0]!.version,
        },
      ],
    });
    const submitted = await caller().inventory.submitCountSession({
      id: saved.id,
      version: saved.version,
    });

    await db
      .update(unitXProduct)
      .set({ isBase: false, updatedAt: new Date().toISOString() })
      .where(eq(unitXProduct.productId, product.id));

    const returned = await caller().inventory.approveCountSession({
      id: submitted.id,
      version: submitted.version,
    });
    expect(returned).toMatchObject({
      status: 'counting',
      approvedLineCount: 0,
      recountLineCount: 1,
    });
    expect(returned.lines[0]).toMatchObject({
      status: 'recount_required',
      recountReasonCode: 'INVENTORY_COUNT_CATALOG_CHANGED',
    });
    expect(
      await db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, product.id)
          )
        )
        .get()
    ).toEqual({ onHand: 4 });
  });

  it('rejects starting a count when a product has ambiguous base units', async () => {
    const product = await seedProduct({ name: 'Ambiguous base unit item', onHand: 4 });
    const competingUnitId = nanoid();
    const now = new Date().toISOString();
    await db.insert(units).values({
      id: competingUnitId,
      tenantId,
      name: 'Competing count unit',
      abbreviation: `CCU-${skuSequence}`,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(unitXProduct).values({
      id: nanoid(),
      productId: product.id,
      unitId: competingUnitId,
      equivalence: 1,
      price: 12,
      isBase: true,
      createdAt: now,
      updatedAt: now,
    });

    await expect(
      caller().inventory.createCountSession({ siteId, productIds: [product.id] })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      message: 'Every counted product must have exactly one active base unit',
    });
    expect(
      await db
        .select()
        .from(inventoryCountSessions)
        .innerJoin(
          inventoryCountLines,
          eq(inventoryCountLines.sessionId, inventoryCountSessions.id)
        )
        .where(
          and(
            eq(inventoryCountSessions.tenantId, tenantId),
            eq(inventoryCountLines.productId, product.id)
          )
        )
        .all()
    ).toHaveLength(0);
  });

  it('rolls back stock and evidence when count replication intent cannot commit', async () => {
    const product = await seedProduct({ name: 'Atomic count item', onHand: 9 });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [product.id],
    });
    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: [{ lineId: created.lines[0]!.id, countedQuantity: 6, version: 0 }],
    });
    const submitted = await caller().inventory.submitCountSession({
      id: created.id,
      version: saved.version,
    });
    const envelope = {
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    };
    const approveContext = () => fresh({ envelope });
    const sqlite = (db as unknown as { $client: { exec: (statement: string) => void } }).$client;
    sqlite.exec(`
      CREATE TEMP TRIGGER fail_inventory_count_movement_sync
      BEFORE INSERT ON sync_outbox
      WHEN NEW.entity_type = 'inventory_movements'
        AND json_extract(NEW.payload, '$.countSessionId') = '${created.id}'
      BEGIN
        SELECT RAISE(ABORT, 'forced inventory count sync failure');
      END;
    `);
    try {
      await expect(
        __withExpectedTestLogs(
          [
            { level: 'error', module: 'trpc-tracing', message: 'trpc procedure error' },
            { level: 'error', module: 'observability', message: 'captured exception' },
          ],
          () =>
            appRouter
              .createCaller(approveContext())
              .inventory.approveCountSession({ id: created.id, version: submitted.version })
        )
      ).rejects.toThrow(/forced inventory count sync failure/);
    } finally {
      sqlite.exec('DROP TRIGGER fail_inventory_count_movement_sync');
    }

    expect(
      await db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, product.id)
          )
        )
        .get()
    ).toEqual({ onHand: 9 });
    expect(await caller().inventory.getCountSession({ id: created.id })).toMatchObject({
      status: 'submitted',
      version: submitted.version,
    });
    expect(
      await db
        .select()
        .from(initialInventory)
        .where(
          and(eq(initialInventory.productId, product.id), eq(initialInventory.mode, 'physical'))
        )
        .all()
    ).toHaveLength(0);
    expect(
      await db
        .select()
        .from(inventoryMovements)
        .where(eq(inventoryMovements.reference, `inventory-count:${created.id}`))
        .all()
    ).toHaveLength(0);
    expect(
      await db
        .select()
        .from(auditLogs)
        .where(
          and(
            eq(auditLogs.tenantId, tenantId),
            eq(auditLogs.resourceId, created.id),
            eq(auditLogs.action, 'inventory.count.approve')
          )
        )
        .all()
    ).toHaveLength(0);

    const approved = await appRouter
      .createCaller(approveContext())
      .inventory.approveCountSession({ id: created.id, version: submitted.version });
    const replayed = await appRouter
      .createCaller(approveContext())
      .inventory.approveCountSession({ id: created.id, version: submitted.version });
    expect(approved).toMatchObject({ status: 'approved' });
    expect(replayed).toEqual(approved);
    expect(
      await db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, product.id)
          )
        )
        .get()
    ).toEqual({ onHand: 6 });
  });

  it('rejects stale devices, overlapping counts, and identity-unsafe products', async () => {
    const product = await seedProduct({ name: 'Two device item', onHand: 7 });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [product.id],
    });
    const secondDeviceContext = () =>
      freshCriticalContext({
        db,
        serverApp: server.app,
        tenantId,
        userId,
        email: 'admin@localhost',
        role: 'manager',
        siteId,
        deviceId: secondDeviceId,
      });
    const fromFirstDevice = await caller().inventory.saveCountSession({
      id: created.id,
      version: 0,
      lines: [{ lineId: created.lines[0]!.id, countedQuantity: 7, version: 0 }],
    });
    await expect(
      appRouter.createCaller(secondDeviceContext()).inventory.saveCountSession({
        id: created.id,
        version: 0,
        lines: [{ lineId: created.lines[0]!.id, countedQuantity: 6, version: 0 }],
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'INVENTORY_COUNT_STALE_VERSION' } });
    await expect(
      appRouter.createCaller(secondDeviceContext()).inventory.createCountSession({
        siteId,
        productIds: [product.id],
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'INVENTORY_COUNT_ALREADY_OPEN' } });
    expect(fromFirstDevice.lines[0]?.countedQuantity).toBe(7);

    const lot = await seedProduct({ name: 'Lot item', onHand: 2, tracksLots: true });
    const serial = await seedProduct({ name: 'Serial item', onHand: 2, tracksSerials: true });
    const parent = await seedProduct({
      name: 'Matrix parent',
      onHand: 2,
      catalogType: 'variant_parent',
    });
    for (const tracked of [lot, serial, parent]) {
      await expect(
        caller().inventory.createCountSession({ siteId, productIds: [tracked.id] })
      ).rejects.toMatchObject({
        cause: { errorCode: 'INVENTORY_COUNT_IDENTITY_TRACKING_REQUIRED' },
      });
    }
  });

  it('allows real variant SKUs and rejection never mutates stock', async () => {
    const parent = await seedProduct({ name: 'Shirt matrix', catalogType: 'variant_parent' });
    const variant = await seedProduct({
      name: 'Shirt blue M',
      onHand: 6,
      catalogType: 'variant',
      variantParentId: parent.id,
    });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [variant.id],
    });
    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: 0,
      lines: [{ lineId: created.lines[0]!.id, countedQuantity: 4, version: 0 }],
    });
    const submitted = await caller().inventory.submitCountSession({
      id: created.id,
      version: saved.version,
    });
    const rejected = await caller().inventory.rejectCountSession({
      id: created.id,
      version: submitted.version,
      reason: 'Recount required',
    });
    expect(rejected).toMatchObject({ status: 'rejected', rejectionReason: 'Recount required' });
    expect(
      await db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, variant.id)
          )
        )
        .get()
    ).toEqual({ onHand: 6 });
    expect(
      await db
        .select()
        .from(inventoryMovements)
        .where(eq(inventoryMovements.reference, `inventory-count:${created.id}`))
        .all()
    ).toHaveLength(0);
  });

  it('scopes sessions by site and hides another tenant count', async () => {
    const product = await seedProduct({ name: 'Site scoped count', onHand: 1 });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [product.id],
    });
    const otherSiteList = await caller().inventory.listCountSessions({
      page: 1,
      perPage: 20,
      siteId: secondSiteId,
    });
    expect(otherSiteList.items.some(item => item.id === created.id)).toBe(false);

    const foreignTenantId = nanoid();
    const foreignCompanyId = nanoid();
    const foreignSiteId = nanoid();
    const foreignUserId = nanoid();
    const foreignCountId = nanoid();
    const now = new Date().toISOString();
    await db.insert(tenants).values({
      id: foreignTenantId,
      name: 'Foreign Count Tenant',
      slug: `foreign-count-${foreignTenantId}`,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(companies).values({
      id: foreignCompanyId,
      tenantId: foreignTenantId,
      name: 'Foreign Company',
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(sites).values({
      id: foreignSiteId,
      tenantId: foreignTenantId,
      companyId: foreignCompanyId,
      name: 'Foreign Site',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(users).values({
      id: foreignUserId,
      tenantId: foreignTenantId,
      email: `foreign-count-${foreignTenantId}@example.test`,
      name: 'Foreign Manager',
      passwordHash: 'not-used-by-this-test',
      role: 'manager',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(inventoryCountSessions).values({
      id: foreignCountId,
      tenantId: foreignTenantId,
      siteId: foreignSiteId,
      status: 'counting',
      isBlind: true,
      createdBy: foreignUserId,
      version: 0,
      createdAt: now,
      updatedAt: now,
    });

    await expect(caller().inventory.getCountSession({ id: foreignCountId })).rejects.toThrow(
      /not found/i
    );
    await expect(
      caller().inventory.createCountSession({ siteId: foreignSiteId, productIds: [product.id] })
    ).rejects.toThrow(/not found|inactive/i);
  });

  it('derives site-specific replenishment from available and open order quantity', async () => {
    const standard = await seedProduct({
      name: 'Reorder rice',
      onHand: 4,
      reserved: 1,
      minStock: 10,
    });
    await db.insert(inventoryBalances).values({
      id: nanoid(),
      tenantId,
      siteId: secondSiteId,
      productId: standard.id,
      onHand: 9,
      reserved: 0,
      createdAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    });
    const lot = await seedProduct({
      name: 'Reorder lot item',
      onHand: 1,
      minStock: 5,
      tracksLots: true,
    });
    const serial = await seedProduct({
      name: 'Reorder serial item',
      onHand: 1,
      minStock: 5,
      tracksSerials: true,
    });
    const parent = await seedProduct({
      name: 'Reorder matrix parent',
      onHand: 1,
      minStock: 5,
      catalogType: 'variant_parent',
    });
    const variant = await seedProduct({
      name: 'Reorder shirt variant',
      onHand: 1,
      minStock: 5,
      catalogType: 'variant',
      variantParentId: parent.id,
    });

    const suggestions = await caller().inventory.listReplenishmentSuggestions({
      page: 1,
      perPage: 100,
      siteId,
    });
    expect(suggestions.items.find(item => item.productId === standard.id)).toMatchObject({
      onHand: 4,
      reserved: 1,
      available: 3,
      onOrder: 0,
      projectedAvailable: 3,
      suggestedQuantity: 7,
      canDraft: true,
      blockedReason: null,
    });
    expect(suggestions.items.find(item => item.productId === lot.id)).toMatchObject({
      canDraft: true,
      blockedReason: null,
    });
    expect(suggestions.items.find(item => item.productId === serial.id)).toMatchObject({
      canDraft: true,
      blockedReason: null,
    });
    expect(suggestions.items.find(item => item.productId === parent.id)).toMatchObject({
      canDraft: false,
      blockedReason: 'catalog_parent',
    });
    expect(suggestions.items.find(item => item.productId === variant.id)).toMatchObject({
      canDraft: true,
      blockedReason: null,
    });

    const otherSite = await caller().inventory.listReplenishmentSuggestions({
      page: 1,
      perPage: 100,
      siteId: secondSiteId,
      search: standard.sku,
    });
    expect(otherSite.items).toEqual([
      expect.objectContaining({
        productId: standard.id,
        available: 9,
        projectedAvailable: 9,
        suggestedQuantity: 1,
      }),
    ]);

    const providerId = nanoid();
    const now = new Date().toISOString();
    await db.insert(providers).values({
      id: providerId,
      tenantId,
      name: 'Replenishment Test Provider',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    const draft = await caller().orders.create({
      providerId,
      status: 'draft',
      items: [{ productId: standard.id, unitId, quantity: 7, costPerUnit: 4 }],
    });
    expect(draft.status).toBe('draft');
    expect(
      await db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, standard.id)
          )
        )
        .get()
    ).toEqual({ onHand: 4 });
    expect(
      (
        await caller().inventory.listReplenishmentSuggestions({
          page: 1,
          perPage: 20,
          siteId,
          search: standard.sku,
        })
      ).items
    ).toHaveLength(0);
    await caller().orders.submitDraft({ id: draft.id });
    expect(
      (
        await caller().inventory.listReplenishmentSuggestions({
          page: 1,
          perPage: 20,
          siteId,
          search: standard.sku,
        })
      ).items
    ).toHaveLength(0);

    const partial = await seedProduct({
      name: 'Partial order projection',
      onHand: 4,
      reserved: 1,
      minStock: 10,
    });
    const partialOrder = await caller().orders.create({
      providerId,
      items: [{ productId: partial.id, unitId, quantity: 5, costPerUnit: 4 }],
    });
    const beforeReceipt = await caller().inventory.listReplenishmentSuggestions({
      page: 1,
      perPage: 20,
      siteId,
      search: partial.sku,
    });
    expect(beforeReceipt.items).toEqual([
      expect.objectContaining({
        productId: partial.id,
        available: 3,
        onOrder: 5,
        projectedAvailable: 8,
        suggestedQuantity: 2,
      }),
    ]);
    await caller().purchases.createFromOrder({
      orderId: partialOrder.id,
      items: [{ orderItemId: partialOrder.items[0]!.id, quantity: 2 }],
    });
    const afterPartialReceipt = await caller().inventory.listReplenishmentSuggestions({
      page: 1,
      perPage: 20,
      siteId,
      search: partial.sku,
    });
    expect(afterPartialReceipt.items).toEqual([
      expect.objectContaining({
        productId: partial.id,
        available: 5,
        onOrder: 3,
        projectedAvailable: 8,
        suggestedQuantity: 2,
      }),
    ]);
  });

  it('prices a replenishment suggestion from the current cost, not the opening one', async () => {
    // The panel has no cost editor, so whatever this returns becomes the
    // costPerUnit of the purchase draft and is frozen into the receipt it
    // becomes. Pricing from products.initial_cost meant any product whose
    // cost had moved since setup produced a wrong draft total, and the
    // ordinary order composer already prices from products.cost.
    const product = await seedProduct({ name: 'Repriced flour', onHand: 1, minStock: 5 });

    // The opening cost stays where it was; the current cost moves.
    await db
      .update(products)
      .set({ cost: 11.5 })
      .where(and(eq(products.id, product.id), eq(products.tenantId, tenantId)))
      .run();
    const stored = await db
      .select({ cost: products.cost, initialCost: products.initialCost })
      .from(products)
      .where(eq(products.id, product.id))
      .get();
    expect(stored?.initialCost).toBe(4);
    expect(stored?.cost).toBe(11.5);

    const suggestions = await caller().inventory.listReplenishmentSuggestions({
      page: 1,
      perPage: 100,
      siteId,
    });
    const suggestion = suggestions.items.find(item => item.productId === product.id);
    expect(suggestion).toBeDefined();
    expect(suggestion?.unitCost).toBe(11.5);
  });

  it('aprueba 19 productos válidos y devuelve solo el afectado a reconteo en un conteo de 20', async () => {
    const seeded = await Promise.all(
      Array.from({ length: 20 }, (_, idx) =>
        seedProduct({ name: `Artículo parcial ${String(idx + 1).padStart(2, '0')}`, onHand: 10 })
      )
    );
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: seeded.map(item => item.id),
    });
    const affectedProduct = seeded[19]!;
    const zeroVarianceProduct = seeded[0]!;
    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: created.lines.map(line => ({
        lineId: line.id,
        version: line.version,
        countedQuantity: line.productId === zeroVarianceProduct.id ? 10 : 8,
      })),
    });
    const submitted = await caller().inventory.submitCountSession({
      id: saved.id,
      version: saved.version,
    });

    applyInventoryBalanceDelta(db, {
      tenantId,
      siteId,
      productId: affectedProduct.id,
      delta: -2,
    });

    const partial = await caller().inventory.approveCountSession({
      id: submitted.id,
      version: submitted.version,
    });
    expect(partial).toMatchObject({
      status: 'counting',
      approvedLineCount: 19,
      recountLineCount: 1,
      cancelledLineCount: 0,
    });
    const zeroLine = partial.lines.find(l => l.productId === zeroVarianceProduct.id)!;
    expect(zeroLine).toMatchObject({ status: 'approved', expectedQuantity: 10, discrepancy: 0 });
    const affectedLine = partial.lines.find(l => l.productId === affectedProduct.id)!;
    expect(affectedLine).toMatchObject({
      status: 'recount_required',
      recountReasonCode: 'INVENTORY_COUNT_BALANCE_CHANGED',
      countedQuantity: null,
      expectedQuantity: null,
      discrepancy: null,
    });

    // Blindness in sync_outbox for recount_required line
    const recountOutbox = db
      .select()
      .from(syncOutbox)
      .where(
        and(
          eq(syncOutbox.tenantId, tenantId),
          eq(syncOutbox.entityType, 'inventory_count_lines'),
          eq(syncOutbox.entityId, affectedLine.id)
        )
      )
      .all()
      .at(-1);
    expect(recountOutbox?.payload).not.toHaveProperty('expectedQuantity');
    expect(recountOutbox?.payload).not.toHaveProperty('discrepancy');

    // Prior-round audit evidence preserved
    const round1Audit = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'inventory.count.approve'),
          eq(auditLogs.resourceId, created.id)
        )
      )
      .all()
      .at(-1);
    expect(round1Audit?.after).toEqual({ status: 'counting' });
    expect(round1Audit?.metadata).toMatchObject({
      partial: true,
      approvedLineCount: 19,
      recountLineCount: 1,
      recountLines: [
        expect.objectContaining({
          lineId: affectedLine.id,
          productId: affectedProduct.id,
          reasonCode: 'INVENTORY_COUNT_BALANCE_CHANGED',
          previousExpectedQuantity: 10,
          previousCountedQuantity: 8,
        }),
      ],
    });

    // Already-approved lines cannot be edited, and approved products are released for a new count
    await expect(
      caller().inventory.saveCountSession({
        id: partial.id,
        version: partial.version,
        lines: [{ lineId: zeroLine.id, version: zeroLine.version, countedQuantity: 9 }],
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'INVENTORY_COUNT_INVALID_STATUS' } });

    const newCountForApproved = await caller().inventory.createCountSession({
      siteId,
      productIds: [zeroVarianceProduct.id],
    });
    expect(newCountForApproved.status).toBe('counting');
    await caller().inventory.cancelCountSession({
      id: newCountForApproved.id,
      version: newCountForApproved.version,
      reason: 'Limpieza de prueba de liberación',
    });

    // Round 2: recount only the affected line (live stock is 8, counted 7 -> -1)
    const recounted = await caller().inventory.saveCountSession({
      id: partial.id,
      version: partial.version,
      lines: [{ lineId: affectedLine.id, version: affectedLine.version, countedQuantity: 7 }],
    });
    const resubmitted = await caller().inventory.submitCountSession({
      id: recounted.id,
      version: recounted.version,
    });
    // Reject blocked once any line is already approved
    await expect(
      caller().inventory.rejectCountSession({
        id: resubmitted.id,
        version: resubmitted.version,
        reason: 'Intento de rechazo bloqueado',
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'INVENTORY_COUNT_INVALID_STATUS' } });

    const completed = await caller().inventory.approveCountSession({
      id: resubmitted.id,
      version: resubmitted.version,
    });
    expect(completed).toMatchObject({
      status: 'approved',
      approvedLineCount: 20,
      recountLineCount: 0,
    });
    expect(
      db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, affectedProduct.id)
          )
        )
        .get()?.onHand
    ).toBe(7);
    // Exactly 19 movements (18 from round 1 + 1 from round 2; zero-variance had 0)
    expect(
      db
        .select()
        .from(inventoryMovements)
        .where(eq(inventoryMovements.reference, `inventory-count:${created.id}`))
        .all()
    ).toHaveLength(19);
  });

  it('toma la instantánea al guardar por primera vez y no reescribe la base en ediciones posteriores', async () => {
    const prodA = await seedProduct({ name: 'Producto instantánea A', onHand: 10 });
    const prodB = await seedProduct({ name: 'Producto instantánea B', onHand: 10 });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [prodA.id, prodB.id],
    });
    const lineA = created.lines.find(l => l.productId === prodA.id)!;
    const lineB = created.lines.find(l => l.productId === prodB.id)!;

    // Count A first
    const afterA = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: [{ lineId: lineA.id, version: lineA.version, countedQuantity: 9 }],
    });
    // Mutate B BEFORE counting B -> should still approve cleanly when B is counted!
    applyInventoryBalanceDelta(db, { tenantId, siteId, productId: prodB.id, delta: -3 });
    const afterB = await caller().inventory.saveCountSession({
      id: afterA.id,
      version: afterA.version,
      lines: [
        {
          lineId: lineB.id,
          version: afterA.lines.find(l => l.id === lineB.id)!.version,
          countedQuantity: 7,
        },
      ],
    });
    const submitted = await caller().inventory.submitCountSession({
      id: afterB.id,
      version: afterB.version,
    });
    const approved = await caller().inventory.approveCountSession({
      id: submitted.id,
      version: submitted.version,
    });
    expect(approved.status).toBe('approved');
    expect(approved.lines.find(l => l.productId === prodB.id)).toMatchObject({
      expectedQuantity: 7,
      countedQuantity: 7,
      discrepancy: 0,
    });

    // Editing a typo on an already-saved line must NOT rebase its snapshot after a sale
    const prodC = await seedProduct({ name: 'Producto sin rebasado C', onHand: 10 });
    const c2 = await caller().inventory.createCountSession({ siteId, productIds: [prodC.id] });
    const s1 = await caller().inventory.saveCountSession({
      id: c2.id,
      version: c2.version,
      lines: [{ lineId: c2.lines[0]!.id, version: c2.lines[0]!.version, countedQuantity: 8 }],
    });
    // Sale happens AFTER C was saved
    applyInventoryBalanceDelta(db, { tenantId, siteId, productId: prodC.id, delta: -1 });
    // Operator fixes typo 8 -> 9 on already-saved pending line
    const s2 = await caller().inventory.saveCountSession({
      id: s1.id,
      version: s1.version,
      lines: [{ lineId: s1.lines[0]!.id, version: s1.lines[0]!.version, countedQuantity: 9 }],
    });
    const sub2 = await caller().inventory.submitCountSession({ id: s2.id, version: s2.version });
    const res2 = await caller().inventory.approveCountSession({
      id: sub2.id,
      version: sub2.version,
    });
    expect(res2.status).toBe('counting');
    expect(res2.lines[0]).toMatchObject({
      status: 'recount_required',
      recountReasonCode: 'INVENTORY_COUNT_BALANCE_CHANGED',
    });
  });

  it('aisla fallos de valoración durante la aplicación mediante SAVEPOINT por línea', async () => {
    const healthy = await seedProduct({ name: 'Producto sano savepoint', onHand: 5 });
    const broken = await seedProduct({ name: 'Producto pozo inconsistente', onHand: -1 });
    // Negative stock whose valuation pool does not zero out when counting 0 triggers
    // an apply-time INVENTORY_VALUE_CHANGED inside applyProductValueDelta.
    db.update(products)
      .set({ inventoryValueCents: -1000, cogsValueCents: -1000, valuationQuantity: -1 })
      .where(eq(products.id, broken.id))
      .run();

    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [healthy.id, broken.id],
    });
    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: created.lines.map(line => ({
        lineId: line.id,
        version: line.version,
        countedQuantity: line.productId === broken.id ? 0 : 4,
      })),
    });
    const submitted = await caller().inventory.submitCountSession({
      id: saved.id,
      version: saved.version,
    });
    const result = await caller().inventory.approveCountSession({
      id: submitted.id,
      version: submitted.version,
    });
    expect(result).toMatchObject({
      status: 'counting',
      approvedLineCount: 1,
      recountLineCount: 1,
    });
    expect(result.lines.find(l => l.productId === healthy.id)?.status).toBe('approved');
    expect(result.lines.find(l => l.productId === broken.id)).toMatchObject({
      status: 'recount_required',
      recountReasonCode: 'INVENTORY_COUNT_VALUE_CHANGED',
    });
    expect(
      db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(eq(inventoryBalances.siteId, siteId), eq(inventoryBalances.productId, healthy.id))
        )
        .get()?.onHand
    ).toBe(4);
    expect(
      db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(eq(inventoryBalances.siteId, siteId), eq(inventoryBalances.productId, broken.id))
        )
        .get()?.onHand
    ).toBe(-1);
  });

  it('cancela un conteo incompleto desde counting preservando el modo ciego y liberando productos', async () => {
    const prodA = await seedProduct({ name: 'Cancelable A', onHand: 10 });
    const prodB = await seedProduct({ name: 'Cancelable B', onHand: 7 });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [prodA.id, prodB.id],
    });
    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: [
        { lineId: created.lines[0]!.id, version: created.lines[0]!.version, countedQuantity: 9 },
      ],
    });
    const cancelled = await caller().inventory.cancelCountSession({
      id: saved.id,
      version: saved.version,
      reason: 'Conteo interrumpido por recepción de camión',
    });
    expect(cancelled).toMatchObject({
      status: 'cancelled',
      cancellationReason: 'Conteo interrumpido por recepción de camión',
      discrepancyLineCount: null,
      cancelledLineCount: 2,
    });
    for (const line of cancelled.lines) {
      expect(line.status).toBe('cancelled');
      expect(line.expectedQuantity).toBeNull();
      expect(line.discrepancy).toBeNull();
    }
    const listRow = (
      await caller().inventory.listCountSessions({ page: 1, perPage: 25, siteId })
    ).items.find(item => item.id === cancelled.id);
    expect(listRow).toMatchObject({
      status: 'cancelled',
      discrepancyLineCount: null,
      cancelledLineCount: 2,
    });
    // Audit log recorded
    const cancelAudit = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'inventory.count.cancel'),
          eq(auditLogs.resourceId, cancelled.id)
        )
      )
      .get();
    expect(cancelAudit).toMatchObject({
      before: { status: 'counting' },
      after: { status: 'cancelled' },
    });
    // Products can immediately enter a fresh count
    const reopened = await caller().inventory.createCountSession({
      siteId,
      productIds: [prodA.id, prodB.id],
    });
    expect(reopened.status).toBe('counting');
    await caller().inventory.cancelCountSession({
      id: reopened.id,
      version: reopened.version,
      reason: 'Cierre de verificación',
    });
  });

  it('cancela líneas pendientes tras aprobación parcial y cierra la sesión como aprobada', async () => {
    const prodA = await seedProduct({ name: 'Parcial aprobado A', onHand: 10 });
    const prodB = await seedProduct({ name: 'Parcial cancelado B', onHand: 10 });
    const created = await caller().inventory.createCountSession({
      siteId,
      productIds: [prodA.id, prodB.id],
    });
    const saved = await caller().inventory.saveCountSession({
      id: created.id,
      version: created.version,
      lines: created.lines.map(line => ({
        lineId: line.id,
        version: line.version,
        countedQuantity: 8,
      })),
    });
    const submitted = await caller().inventory.submitCountSession({
      id: saved.id,
      version: saved.version,
    });
    applyInventoryBalanceDelta(db, { tenantId, siteId, productId: prodB.id, delta: -1 });
    const partial = await caller().inventory.approveCountSession({
      id: submitted.id,
      version: submitted.version,
    });
    expect(partial).toMatchObject({
      status: 'counting',
      approvedLineCount: 1,
      recountLineCount: 1,
    });

    const closed = await caller().inventory.cancelCountSession({
      id: partial.id,
      version: partial.version,
      reason: 'Se recontará en el siguiente turno',
    });
    expect(closed).toMatchObject({
      status: 'approved',
      approvedLineCount: 1,
      cancelledLineCount: 1,
      recountLineCount: 0,
      cancellationReason: 'Se recontará en el siguiente turno',
      discrepancyLineCount: 1,
    });
    expect(closed.lines.find(l => l.productId === prodA.id)).toMatchObject({
      status: 'approved',
      expectedQuantity: 10,
      discrepancy: -2,
    });
    expect(closed.lines.find(l => l.productId === prodB.id)).toMatchObject({
      status: 'cancelled',
      expectedQuantity: null,
      discrepancy: null,
    });
  });

  it('mantiene idempotencia, concurrencia y rollback transaccional al aprobar y cancelar conteos', async () => {
    const prod = await seedProduct({ name: 'Producto idempotente', onHand: 5 });
    const created = await caller().inventory.createCountSession({ siteId, productIds: [prod.id] });
    const cancelEnvelope = {
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    };
    const firstCancel = await appRouter
      .createCaller(fresh({ envelope: cancelEnvelope }))
      .inventory.cancelCountSession({
        id: created.id,
        version: created.version,
        reason: 'Cancelación idempotente',
      });
    const replayCancel = await appRouter
      .createCaller(fresh({ envelope: cancelEnvelope }))
      .inventory.cancelCountSession({
        id: created.id,
        version: created.version,
        reason: 'Cancelación idempotente',
      });
    expect(replayCancel).toEqual(firstCancel);

    // Concurrent approve with distinct keys: one succeeds, one conflicts, zero duplicate adjustments
    const prod2 = await seedProduct({ name: 'Producto concurrente', onHand: 10 });
    const c2 = await caller().inventory.createCountSession({ siteId, productIds: [prod2.id] });
    const s2 = await caller().inventory.saveCountSession({
      id: c2.id,
      version: c2.version,
      lines: [{ lineId: c2.lines[0]!.id, version: c2.lines[0]!.version, countedQuantity: 7 }],
    });
    const sub2 = await caller().inventory.submitCountSession({ id: s2.id, version: s2.version });
    const [r1, r2] = await Promise.allSettled([
      caller().inventory.approveCountSession({ id: sub2.id, version: sub2.version }),
      caller().inventory.approveCountSession({ id: sub2.id, version: sub2.version }),
    ]);
    expect([r1.status, r2.status].sort()).toEqual(['fulfilled', 'rejected']);
    expect(
      db
        .select()
        .from(inventoryMovements)
        .where(eq(inventoryMovements.reference, `inventory-count:${sub2.id}`))
        .all()
    ).toHaveLength(1);

    // Failed command-envelope completion on cancelCountSession rolls back cleanly
    const prod3 = await seedProduct({ name: 'Producto rollback cancelar', onHand: 6 });
    const c3 = await caller().inventory.createCountSession({ siteId, productIds: [prod3.id] });
    rawSqliteClient(db)!.exec(
      "CREATE TRIGGER cancel_idem_fail BEFORE UPDATE ON idempotency_keys WHEN NEW.operation_kind = 'inventory.cancelCountSession' AND NEW.status = 'succeeded' BEGIN SELECT RAISE(ABORT, 'fallo simulado al completar cancelación'); END"
    );
    try {
      await __withExpectedTestLogs(
        [
          { level: 'error', module: 'trpc-tracing', message: 'trpc procedure error' },
          { level: 'error', module: 'observability', message: 'captured exception' },
        ],
        () =>
          expect(
            caller().inventory.cancelCountSession({
              id: c3.id,
              version: c3.version,
              reason: 'Prueba de rollback',
            })
          ).rejects.toThrow('fallo simulado al completar cancelación')
      );
    } finally {
      rawSqliteClient(db)!.exec('DROP TRIGGER cancel_idem_fail');
    }
    expect(
      db
        .select({ status: inventoryCountSessions.status })
        .from(inventoryCountSessions)
        .where(eq(inventoryCountSessions.id, c3.id))
        .get()?.status
    ).toBe('counting');
    await caller().inventory.cancelCountSession({
      id: c3.id,
      version: c3.version,
      reason: 'Limpieza final tras rollback',
    });
  });

  it('limpia a null las cinco columnas de valoración cuando la instantánea falla al guardar o al recontar', async () => {
    // 1. Drift valuation pool before first save so trySnapshotCountValue fails
    const driftOnSaveProd = await seedProduct({
      name: 'Producto valor desviado al guardar',
      onHand: 10,
    });
    const sessionA = await caller().inventory.createCountSession({
      siteId,
      productIds: [driftOnSaveProd.id],
    });
    const lineA = sessionA.lines[0]!;

    db.update(inventoryBalances)
      .set({ onHand: 12, version: 3 })
      .where(
        and(
          eq(inventoryBalances.tenantId, tenantId),
          eq(inventoryBalances.siteId, siteId),
          eq(inventoryBalances.productId, driftOnSaveProd.id)
        )
      )
      .run();
    db.update(products)
      .set({ inventoryValueCents: 4000, cogsValueCents: 4000, valuationQuantity: 99 })
      .where(and(eq(products.id, driftOnSaveProd.id), eq(products.tenantId, tenantId)))
      .run();

    const savedA = await caller().inventory.saveCountSession({
      id: sessionA.id,
      version: sessionA.version,
      lines: [{ lineId: lineA.id, version: lineA.version, countedQuantity: 12 }],
    });
    const storedAfterSave = db
      .select({
        expectedQuantity: inventoryCountLines.expectedQuantity,
        expectedBalanceVersion: inventoryCountLines.expectedBalanceVersion,
        expectedValuationVersion: inventoryCountLines.expectedValuationVersion,
        expectedValuationQuantity: inventoryCountLines.expectedValuationQuantity,
        expectedInventoryValueCents: inventoryCountLines.expectedInventoryValueCents,
        expectedCogsValueCents: inventoryCountLines.expectedCogsValueCents,
        cogsUnitCostSnapshot: inventoryCountLines.cogsUnitCostSnapshot,
      })
      .from(inventoryCountLines)
      .where(eq(inventoryCountLines.id, lineA.id))
      .get();
    expect(storedAfterSave).toEqual({
      expectedQuantity: 12,
      expectedBalanceVersion: 3,
      expectedValuationVersion: null,
      expectedValuationQuantity: null,
      expectedInventoryValueCents: null,
      expectedCogsValueCents: null,
      cogsUnitCostSnapshot: null,
    });
    await caller().inventory.cancelCountSession({
      id: savedA.id,
      version: savedA.version,
      reason: 'Limpieza tras verificación de guardado',
    });

    // 2. Drift valuation pool before approval so recount refresh nulls all 5 valuation columns
    const healthyProd = await seedProduct({ name: 'Producto sano para reconteo', onHand: 10 });
    const driftOnRecountProd = await seedProduct({
      name: 'Producto valor desviado al aprobar',
      onHand: 10,
    });
    const sessionB = await caller().inventory.createCountSession({
      siteId,
      productIds: [healthyProd.id, driftOnRecountProd.id],
    });
    const savedB = await caller().inventory.saveCountSession({
      id: sessionB.id,
      version: sessionB.version,
      lines: sessionB.lines.map(line => ({
        lineId: line.id,
        version: line.version,
        countedQuantity: 9,
      })),
    });
    const submittedB = await caller().inventory.submitCountSession({
      id: savedB.id,
      version: savedB.version,
    });

    db.update(inventoryBalances)
      .set({ onHand: 11, version: 4 })
      .where(
        and(
          eq(inventoryBalances.tenantId, tenantId),
          eq(inventoryBalances.siteId, siteId),
          eq(inventoryBalances.productId, driftOnRecountProd.id)
        )
      )
      .run();
    db.update(products)
      .set({ inventoryValueCents: 4000, cogsValueCents: 4000, valuationQuantity: 77 })
      .where(and(eq(products.id, driftOnRecountProd.id), eq(products.tenantId, tenantId)))
      .run();

    const partialB = await caller().inventory.approveCountSession({
      id: submittedB.id,
      version: submittedB.version,
    });
    expect(partialB).toMatchObject({
      status: 'counting',
      approvedLineCount: 1,
      recountLineCount: 1,
    });
    const recountLineB = partialB.lines.find(l => l.productId === driftOnRecountProd.id)!;
    const storedAfterRecount = db
      .select({
        status: inventoryCountLines.status,
        expectedQuantity: inventoryCountLines.expectedQuantity,
        expectedBalanceVersion: inventoryCountLines.expectedBalanceVersion,
        expectedValuationVersion: inventoryCountLines.expectedValuationVersion,
        expectedValuationQuantity: inventoryCountLines.expectedValuationQuantity,
        expectedInventoryValueCents: inventoryCountLines.expectedInventoryValueCents,
        expectedCogsValueCents: inventoryCountLines.expectedCogsValueCents,
        cogsUnitCostSnapshot: inventoryCountLines.cogsUnitCostSnapshot,
      })
      .from(inventoryCountLines)
      .where(eq(inventoryCountLines.id, recountLineB.id))
      .get();
    expect(storedAfterRecount).toEqual({
      status: 'recount_required',
      expectedQuantity: 11,
      expectedBalanceVersion: 4,
      expectedValuationVersion: null,
      expectedValuationQuantity: null,
      expectedInventoryValueCents: null,
      expectedCogsValueCents: null,
      cogsUnitCostSnapshot: null,
    });
    await caller().inventory.cancelCountSession({
      id: partialB.id,
      version: partialB.version,
      reason: 'Limpieza tras verificación de reconteo',
    });
  });
});
