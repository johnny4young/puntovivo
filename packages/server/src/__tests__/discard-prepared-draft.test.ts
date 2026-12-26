/**
 * Descartar una cuenta con comida ya preparada o con precuenta impresa: exige
 * motivo y aprobación, y registra los platos como merma en vez de devolverlos.
 */
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { and, desc, eq, inArray } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase, type DatabaseInstance } from '../db/index.js';
import {
  auditLogs,
  cashSessions,
  hardwareOutbox,
  inventoryBalances,
  inventoryLots,
  inventoryMovements,
  kdsLineDispatches,
  kdsOrderEvents,
  kdsOrderLines,
  kdsOrders,
  kdsOutbox,
  managerApprovalRequests,
  products,
  restaurantChecks,
  restaurantServices,
  restaurantTables,
  saleItemLots,
  saleItems,
  sales,
  sitePeripherals,
  sites,
  tenants,
  units,
  users,
} from '../db/schema.js';
import { resolveTenantLocale } from '../services/tenant-locale.js';
import { hashStaffPin } from '../security/staffPins.js';
import { registerDevice } from '../services/devices/devicesService.js';
import {
  __setEscPosTransportForTest,
  EscPosTransportError,
} from '../services/peripherals/escpos/transport.js';
import {
  createHardwareWorker,
  setDefaultHardwareWorker,
} from '../services/peripherals/hardware-worker.js';
import type { NormalizedHardwareErrorKind } from '../services/peripherals/types.js';
import {
  DEFAULT_LOSS_PREVENTION_SETTINGS,
  writeLossPreventionSettings,
  type LossPreventionSettings,
} from '../services/loss-prevention/index.js';
import { computeComprehensiveDayCloseReport } from '../services/reports/comprehensive-day-close.js';
import { calendarDayInTimeZone } from '../services/reports/day-window.js';
import { computeProfitInventoryShrinkage } from '../services/reports/profit-shrinkage.js';
import { appRouter } from '../trpc/router.js';
import { comprehensiveDayCloseReportOutput } from '../trpc/schemas/reports.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';

type Role = 'admin' | 'manager' | 'cashier';
interface Person {
  id: string;
  role: Role;
  fresh: ReturnType<typeof makeFreshContextFactory>;
}

const REASON = 'El cliente se fue sin pagar';
const PIN = '135790';
const DAY_MS = 86_400_000;

let server: PuntovivoServer;
let db: DatabaseInstance;
let tenantId: string;
let siteId: string;
let otherSiteId: string;
let unitId: string;
let admin: Person;
let manager: Person;
let secondManager: Person;
let cashier: Person;
let otherCashier: Person;

const as = (person: Person, atSite = siteId) => {
  const context = person.fresh({ siteId: atSite });
  // Queries read the device from the context; the command envelope reads the header.
  const requestDeviceId = context.req.headers['x-device-id'] as string;
  return appRouter.createCaller({ ...context, requestDeviceId });
};

async function person(role: Role, existingId?: string): Promise<Person> {
  const id = existingId ?? nanoid();
  const now = new Date().toISOString();
  if (!existingId) {
    db.insert(users)
      .values({
        id,
        tenantId,
        email: `${id}@test.invalid`,
        name: `${role} ${id.slice(0, 4)}`,
        passwordHash: 'unused',
        staffPinHash: await hashStaffPin(PIN),
        role,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
  }
  const { deviceId } = await registerDevice(db, { tenantId, userId: id, kind: 'web', name: role });
  return {
    id,
    role,
    fresh: makeFreshContextFactory({
      db,
      serverApp: server.app,
      tenantId,
      userId: id,
      email: `${id}@test.invalid`,
      deviceId,
      siteId,
      defaultRole: role,
    }),
  };
}

function openDrawer(owner: Person, atSite = siteId): string {
  const id = nanoid();
  const now = new Date().toISOString();
  db.insert(cashSessions)
    .values({
      id,
      tenantId,
      siteId: atSite,
      cashierId: owner.id,
      registerName: `Caja ${id.slice(0, 5)}`,
      openingFloat: 0,
      openingCountDenominations: [],
      expectedBalance: 0,
      status: 'open',
      openedAt: now,
      createdAt: now,
      updatedAt: now,
    })
    .run();
  return id;
}

async function dish(overrides: Record<string, unknown> = {}): Promise<string> {
  const created = await as(admin).products.create({
    name: `Plato ${nanoid(5)}`,
    sku: nanoid(8),
    price: 100,
    cost: 40,
    taxRate: 0,
    stock: 50,
    unitAssignments: [{ unitId, equivalence: 1, price: 100, isBase: true }],
    ...overrides,
  } as never);
  return created.id;
}

const line = (productId: string, quantity = 1) => ({
  productId,
  unitId,
  quantity,
  unitPrice: 100,
  discount: 0,
  taxRate: 0,
  courseKey: 'main' as const,
  modifiers: [] as never[],
});

interface Account {
  tableId: string;
  saleId: string;
  checkId: string;
  itemIds: string[];
}

function createTable(): string {
  const id = nanoid();
  const now = new Date().toISOString();
  db.insert(restaurantTables)
    .values({
      id,
      tenantId,
      siteId,
      name: `Mesa ${id.slice(0, 6)}`,
      seatCount: 6,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    })
    .run();
  return id;
}

async function seat(
  items: ReadonlyArray<ReturnType<typeof line>>,
  tableId = createTable()
): Promise<Account> {
  const opened = await as(cashier).restaurantServices.openCheck({
    tableId,
    guestCount: 2,
    priceTier: 1,
    diners: [],
    items: items as never,
  });
  return account(opened.id, tableId);
}

function account(saleId: string, tableId: string): Account {
  return {
    tableId,
    saleId,
    checkId: db
      .select({ id: restaurantChecks.id })
      .from(restaurantChecks)
      .where(eq(restaurantChecks.saleId, saleId))
      .get()!.id,
    itemIds: itemsOf(saleId).map(item => item.id),
  };
}

const itemsOf = (saleId: string) =>
  db.select().from(saleItems).where(eq(saleItems.saleId, saleId)).all();
const kitchenLine = (saleItemId: string) =>
  db.select().from(kdsOrderLines).where(eq(kdsOrderLines.sourceSaleItemId, saleItemId)).get()!;
const checkVersion = (checkId: string) =>
  db.select().from(restaurantChecks).where(eq(restaurantChecks.id, checkId)).get()!.version;
const views = (...checkIds: string[]) =>
  checkIds.map(checkId => ({ checkId, version: checkVersion(checkId) }));
const wait = () => new Promise(resolve => setTimeout(resolve, 5));

async function cook(saleItemId: string, ...steps: Array<'pending' | 'preparing' | 'ready'>) {
  for (const status of steps) {
    const current = kitchenLine(saleItemId);
    await as(cashier).kds.transitionLine({
      orderId: current.orderId,
      lineId: current.id,
      expectedVersion: current.version,
      status,
    });
  }
}

/** The ownership rule is not under test here: every fragment belongs to the cashier. */
function giveToCashier(saleId: string): string {
  db.update(sales)
    .set({ suspendedBy: cashier.id, createdBy: cashier.id })
    .where(eq(sales.id, saleId))
    .run();
  return saleId;
}

async function splitEqually(source: Account, parts = 2): Promise<Account[]> {
  const result = await as(cashier).restaurantServices.splitEqual({
    tableId: source.tableId,
    checkId: source.checkId,
    expectedCheckVersion: checkVersion(source.checkId),
    parts,
  });
  return result.checks.map(check => account(check.saleId, source.tableId));
}

async function splitDish(source: Account, saleItemId: string): Promise<Account> {
  const open = db
    .select({ id: restaurantChecks.id })
    .from(restaurantChecks)
    .innerJoin(sales, eq(sales.id, restaurantChecks.saleId))
    .where(and(eq(sales.tableId, source.tableId), eq(sales.status, 'draft')))
    .all()
    .map(check => check.id);
  const result = await as(cashier).restaurantServices.splitSharedLine({
    tableId: source.tableId,
    checks: views(...open),
    saleItemId,
    targetCheckIds: [source.checkId, null],
  });
  const created = result.checks.find(check => !open.includes(check.checkId))!;
  return account(created.saleId, source.tableId);
}

/** Splits audited before fragments were linked carry no `fragments`. */
function forgetFragmentLinks() {
  for (const row of db
    .select()
    .from(auditLogs)
    .where(
      inArray(auditLogs.action, [
        'restaurant_check.split_equal',
        'restaurant_check.split_shared_line',
      ])
    )
    .all()) {
    const { fragments, ...metadata } = row.metadata ?? {};
    void fragments;
    db.update(auditLogs).set({ metadata }).where(eq(auditLogs.id, row.id)).run();
  }
}

/** Turn the kitchen ticket of a sale back into the shape used before kitchen lines existed. */
function downgradeToLegacy(saleId: string, status: 'pending' | 'ready') {
  const order = db.select().from(kdsOrders).where(eq(kdsOrders.saleId, saleId)).get()!;
  db.delete(kdsLineDispatches)
    .where(
      inArray(
        kdsLineDispatches.sourceSaleItemId,
        itemsOf(saleId).map(item => item.id)
      )
    )
    .run();
  db.delete(kdsOrderLines).where(eq(kdsOrderLines.orderId, order.id)).run();
  const events = db.select().from(kdsOrderEvents).where(eq(kdsOrderEvents.orderId, order.id)).all();
  for (const event of events) {
    db.delete(kdsOutbox).where(eq(kdsOutbox.eventId, event.id)).run();
    db.delete(kdsOrderEvents).where(eq(kdsOrderEvents.id, event.id)).run();
  }
  db.update(kdsOrders)
    .set({
      snapshotVersion: 1,
      dispatchKey: 'legacy',
      itemsJson: JSON.stringify(
        (JSON.parse(order.itemsJson) as Array<Record<string, unknown>>).map(item => ({
          saleItemId: item.saleItemId,
          productId: item.productId,
          productName: item.productName,
          quantity: item.quantity,
          notes: null,
        }))
      ),
      status,
      readyAt: status === 'ready' ? new Date().toISOString() : null,
    })
    .where(eq(kdsOrders.id, order.id))
    .run();
  return order.id;
}

async function paperDish(mode: 'tcp' | 'site_printer' = 'tcp'): Promise<string> {
  const code = `papel-${nanoid(5)
    .toLowerCase()
    .replace(/[^a-z0-9]/g, 'x')}`;
  const station = await as(manager).kds.saveStation({
    siteId,
    code,
    name: 'Parrilla',
    isActive: true,
    position: 1,
    expectedVersion: 0,
    printerConfig: {
      mode,
      ...(mode === 'tcp' ? { host: '192.168.1.55', port: 9100 } : {}),
      paperWidth: '80mm',
      characterSet: 'cp858',
      copies: 1,
    },
  });
  const productId = await dish();
  await as(manager).kds.saveRoutingRule({
    siteId,
    targetKind: 'product',
    targetId: productId,
    route: 'station',
    stationId: station.id,
    expectedRuleId: null,
    expectedVersion: 0,
  });
  return productId;
}

/** Freeze the print job in one state, out of reach of the background worker. */
function setComanda(saleItemId: string, patch: Partial<typeof hardwareOutbox.$inferInsert>) {
  const result = db
    .update(hardwareOutbox)
    .set({
      lastError: null,
      claimToken: null,
      nextRetryAt: new Date(Date.now() + DAY_MS).toISOString(),
      ...patch,
    })
    .where(eq(hardwareOutbox.idempotencyKey, `kds-comanda:${kitchenLine(saleItemId).orderId}:c1`))
    .run();
  expect(result.changes).toBe(1);
}

const comandaOf = (saleItemId: string) =>
  db
    .select()
    .from(hardwareOutbox)
    .where(eq(hardwareOutbox.idempotencyKey, `kds-comanda:${kitchenLine(saleItemId).orderId}:c1`))
    .get()!;

const transportError = (kind: NormalizedHardwareErrorKind) => async () => {
  throw new EscPosTransportError(kind, { kind, message: kind });
};

/** One attempt of the real worker on this comanda; every other job waits. */
async function attemptComanda(
  saleItemId: string,
  write: () => Promise<void>,
  outcome = 'retrying'
) {
  const { id } = comandaOf(saleItemId);
  db.update(hardwareOutbox)
    .set({ nextRetryAt: new Date(Date.now() + DAY_MS).toISOString() })
    .run();
  db.update(hardwareOutbox).set({ nextRetryAt: null }).where(eq(hardwareOutbox.id, id)).run();
  __setEscPosTransportForTest({ write, close: async () => {} });
  const result = await createHardwareWorker({ db }).tickOnce(tenantId);
  expect(result).toMatchObject({ rowId: id, outcome });
}

/** Stored directly: registering it would reject a configuration that is no longer valid. */
function sitePrinter(config: Record<string, unknown>) {
  const now = new Date().toISOString();
  db.insert(sitePeripherals)
    .values({
      id: nanoid(),
      tenantId,
      siteId,
      kind: 'printer',
      driver: 'escpos',
      displayName: 'Impresora de la sede',
      config,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    })
    .run();
}

/** The table was opened with the till clock one hour fast, corrected before what came next. */
function openedWithFastClock(saleId: string) {
  const { serviceId } = db
    .select()
    .from(restaurantChecks)
    .where(eq(restaurantChecks.saleId, saleId))
    .get()!;
  db.update(restaurantServices)
    .set({ openedAt: new Date(Date.now() + 3_600_000).toISOString() })
    .where(eq(restaurantServices.id, serviceId))
    .run();
}

/** Same correction, applied after the last audited action of this kind. */
function auditedWithFastClock(
  action: 'restaurant_check.precheck_printed' | 'restaurant_check.split_equal'
) {
  const row = db.select().from(auditLogs).where(eq(auditLogs.action, action)).all().at(-1)!;
  db.update(auditLogs)
    .set({ createdAt: new Date(Date.now() + 3_600_000).toISOString() })
    .where(eq(auditLogs.id, row.id))
    .run();
}

/** Prechecks audited before the dishes were recorded only name the table. */
function forgetPrintedDishes(tableId: string) {
  const row = db
    .select()
    .from(auditLogs)
    .where(eq(auditLogs.action, 'restaurant_check.precheck_printed'))
    .all()
    .find(entry => entry.resourceId === tableId)!;
  const { saleItemIds, ...after } = row.after ?? {};
  void saleItemIds;
  db.update(auditLogs).set({ after }).where(eq(auditLogs.id, row.id)).run();
}

const failedWith = (errorCode: string) => ({
  status: 'retrying' as const,
  lastError: { errorCode, providerMessage: 'x', recoverable: true },
});

const printPrecheck = (target: Pick<Account, 'tableId'>, checkId?: string) =>
  as(cashier).restaurantServices.printPrecheck({
    tableId: target.tableId,
    ...(checkId ? { checkId } : {}),
  });

function onHand(productId: string): number {
  return db
    .select({ onHand: inventoryBalances.onHand })
    .from(inventoryBalances)
    .where(and(eq(inventoryBalances.productId, productId), eq(inventoryBalances.siteId, siteId)))
    .get()!.onHand;
}

const pools = (productId: string) => {
  const row = db.select().from(products).where(eq(products.id, productId)).get()!;
  return [row.inventoryValueCents, row.cogsValueCents, row.valuationQuantity];
};
const movementsOf = (productId: string) =>
  db.select().from(inventoryMovements).where(eq(inventoryMovements.productId, productId)).all();
const discardAudit = (saleId: string) =>
  db
    .select()
    .from(auditLogs)
    .where(and(eq(auditLogs.resourceId, saleId), eq(auditLogs.action, 'sale.discard')))
    .get();
const triggersOf = (saleId: string) =>
  db
    .select()
    .from(auditLogs)
    .where(eq(auditLogs.action, 'loss_prevention.triggered'))
    .all()
    .filter(row => row.metadata?.actionResourceId === saleId);

/** Everything a rejected discard must leave alone. */
function worldOf(saleId: string) {
  const items = itemsOf(saleId);
  return {
    sale: db.select().from(sales).where(eq(sales.id, saleId)).get(),
    stock: items.map(item => onHand(item.productId)),
    lots: db.select().from(inventoryLots).all(),
    kitchen: db.select().from(kdsOrderLines).all(),
    movements: db.select().from(inventoryMovements).all().length,
  };
}

const requestDiscard = (saleId: string, who = cashier, atSite = siteId) =>
  as(who, atSite).managerApprovals.request({
    action: 'sale_discard',
    reason: REASON,
    resourceType: 'sale',
    resourceId: saleId,
    // The server must ignore what the client says about the draft.
    summary: { label: 'forged', amount: 1, currencyCode: 'USD' },
  });

const decide = (requestId: string, requester = cashier, approver = manager) =>
  as(requester).managerApprovals.decideWithPin({
    requestId,
    approverId: approver.id,
    pin: PIN,
    decision: 'approved',
  });

async function approvedRequest(saleId: string): Promise<string> {
  const request = await requestDiscard(saleId);
  await decide(request.id);
  return request.id;
}

const errorCode = (code: string) => ({ cause: expect.objectContaining({ errorCode: code }) });

function configurePolicies(
  role: 'cashier' | 'manager',
  patch: Partial<LossPreventionSettings['roles']['manager']['shift']['voids']>,
  dualThreshold?: number
) {
  const settings = structuredClone(DEFAULT_LOSS_PREVENTION_SETTINGS);
  Object.assign(settings.roles[role].shift.voids, patch);
  if (dualThreshold !== undefined) {
    settings.roles[role].dualApproval = { enabled: true, thresholdAmount: dualThreshold };
  }
  writeLossPreventionSettings(db, tenantId, settings);
}
const resetPolicies = () =>
  writeLossPreventionSettings(db, tenantId, structuredClone(DEFAULT_LOSS_PREVENTION_SETTINGS));

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
  // Only the attempts a test asks for may touch a comanda.
  setDefaultHardwareWorker(null);
  db = getDatabase();
  const owner = db.select().from(users).where(eq(users.email, 'admin@localhost')).get()!;
  tenantId = owner.tenantId;
  const site = db.select().from(sites).where(eq(sites.tenantId, tenantId)).get()!;
  siteId = site.id;
  otherSiteId = nanoid();
  db.insert(sites)
    .values({ ...site, id: otherSiteId, name: 'Sede Norte' })
    .run();
  unitId = db
    .select()
    .from(units)
    .where(and(eq(units.tenantId, tenantId), eq(units.abbreviation, 'UND')))
    .get()!.id;
  const tenant = db.select().from(tenants).where(eq(tenants.id, tenantId)).get()!;
  const settings = (tenant.settings ?? {}) as { modules?: Record<string, boolean> };
  db.update(tenants)
    .set({
      settings: {
        ...settings,
        modules: { ...settings.modules, 'dine-in': true, kds: true, 'tip-split': true },
      },
    })
    .where(eq(tenants.id, tenantId))
    .run();
  admin = await person('admin', owner.id);
  manager = await person('manager');
  secondManager = await person('manager');
  cashier = await person('cashier');
  otherCashier = await person('cashier');
  openDrawer(cashier);
  openDrawer(admin);
});

afterEach(() => {
  vi.useRealTimers();
  __setEscPosTransportForTest(null);
  db.delete(sitePeripherals).where(eq(sitePeripherals.tenantId, tenantId)).run();
});

afterAll(async () => {
  await server.close();
});

const PREPARED_SIGNALS: Array<[string, () => Promise<string>]> = [
  [
    'un plato en preparación',
    async () => {
      const a = await seat([line(await dish())]);
      await cook(a.itemIds[0]!, 'preparing');
      return a.saleId;
    },
  ],
  [
    'un plato listo',
    async () => {
      const a = await seat([line(await dish())]);
      await cook(a.itemIds[0]!, 'ready');
      return a.saleId;
    },
  ],
  [
    'un plato listo que la cocina devolvió a pendiente',
    async () => {
      const a = await seat([line(await dish())]);
      await cook(a.itemIds[0]!, 'ready', 'pending');
      expect(kitchenLine(a.itemIds[0]!)).toMatchObject({ status: 'pending', readyAt: null });
      return a.saleId;
    },
  ],
  [
    'una comanda impresa',
    async () => {
      const a = await seat([line(await paperDish())]);
      setComanda(a.itemIds[0]!, { status: 'printed' });
      return a.saleId;
    },
  ],
  [
    'una comanda que falló mientras se escribía',
    async () => {
      const a = await seat([line(await paperDish())]);
      setComanda(a.itemIds[0]!, failedWith('PROTOCOL_ERROR'));
      return a.saleId;
    },
  ],
  [
    'una comanda que se imprimió a medias y luego encontró la impresora apagada',
    async () => {
      const a = await seat([line(await paperDish())]);
      await attemptComanda(a.itemIds[0]!, transportError('PROTOCOL_ERROR'));
      await attemptComanda(a.itemIds[0]!, transportError('DEVICE_OFFLINE'));
      expect(comandaOf(a.itemIds[0]!).lastError).toMatchObject({ errorCode: 'DEVICE_OFFLINE' });
      return a.saleId;
    },
  ],
  [
    'una comanda dudosa que el administrador volvió a poner en cola',
    async () => {
      const a = await seat([line(await paperDish())]);
      await attemptComanda(a.itemIds[0]!, transportError('PROTOCOL_ERROR'));
      await as(admin).peripherals.retryHardwareOutbox({ id: comandaOf(a.itemIds[0]!).id });
      expect(comandaOf(a.itemIds[0]!)).toMatchObject({
        status: 'queued',
        attempts: 0,
        lastError: null,
      });
      return a.saleId;
    },
  ],
  [
    'una comanda dudosa de la versión anterior que luego encontró la impresora apagada',
    async () => {
      const a = await seat([line(await paperDish())]);
      setComanda(a.itemIds[0]!, failedWith('PROTOCOL_ERROR'));
      await attemptComanda(a.itemIds[0]!, transportError('DEVICE_OFFLINE'));
      expect(comandaOf(a.itemIds[0]!).lastError).toMatchObject({ errorCode: 'DEVICE_OFFLINE' });
      return a.saleId;
    },
  ],
  [
    'una comanda dudosa de la versión anterior que el administrador volvió a poner en cola',
    async () => {
      const a = await seat([line(await paperDish())]);
      setComanda(a.itemIds[0]!, failedWith('UNKNOWN'));
      await as(admin).peripherals.retryHardwareOutbox({ id: comandaOf(a.itemIds[0]!).id });
      expect(comandaOf(a.itemIds[0]!)).toMatchObject({ status: 'queued', lastError: null });
      return a.saleId;
    },
  ],
  [
    'una comanda que quedó a medias cuando se cerró la aplicación',
    async () => {
      const a = await seat([line(await paperDish())]);
      setComanda(a.itemIds[0]!, {
        status: 'submitting',
        claimToken: 'cerrada',
        lockedAt: new Date(Date.now() - DAY_MS).toISOString(),
      });
      // Starting the worker sweeps the claims a previous run left behind.
      const worker = createHardwareWorker({ db });
      worker.start();
      await vi.waitFor(() => expect(comandaOf(a.itemIds[0]!).status).toBe('queued'));
      await worker.stop();
      expect(comandaOf(a.itemIds[0]!)).toMatchObject({ attempts: 0, lastError: null });
      return a.saleId;
    },
  ],
  [
    'una comanda que agotó el tiempo de impresión y luego encontró la impresora apagada',
    async () => {
      const a = await seat([line(await paperDish())]);
      vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
      const attempt = attemptComanda(a.itemIds[0]!, () => new Promise(() => {}));
      await vi.advanceTimersByTimeAsync(30_000);
      await attempt;
      vi.useRealTimers();
      expect(comandaOf(a.itemIds[0]!).lastError).toMatchObject({ errorCode: 'UNKNOWN' });
      await attemptComanda(a.itemIds[0]!, transportError('DEVICE_OFFLINE'));
      return a.saleId;
    },
  ],
  [
    'una precuenta impresa después de atrasar el reloj de la caja',
    async () => {
      const a = await seat([line(await dish())]);
      openedWithFastClock(a.saleId);
      await printPrecheck(a);
      return a.saleId;
    },
  ],
  [
    'una precuenta impresa antes de atrasar el reloj y dividir la cuenta',
    async () => {
      const a = await seat([line(await dish())]);
      openedWithFastClock(a.saleId);
      await printPrecheck(a);
      auditedWithFastClock('restaurant_check.precheck_printed');
      return (await splitEqually(a))[1]!.saleId;
    },
  ],
  [
    'una precuenta impresa',
    async () => {
      const a = await seat([line(await dish())]);
      await printPrecheck(a);
      return a.saleId;
    },
  ],
  [
    'una precuenta impresa antes de mover la mesa y dividir la cuenta',
    async () => {
      const a = await seat([line(await dish()), line(await dish())]);
      await printPrecheck(a);
      await wait();
      const tableId = createTable();
      await as(manager).sales.changeTable({ saleId: a.saleId, tableId });
      const split = await as(manager).sales.splitDraft({
        sourceSaleId: a.saleId,
        saleItemIds: [a.itemIds[1]!],
        tableId,
      });
      return giveToCashier(split.created.id);
    },
  ],
  [
    'una precuenta impresa cuyo plato pasó a otra cuenta',
    async () => {
      const a = await seat([line(await dish()), line(await dish())]);
      await printPrecheck(a);
      const result = await as(manager).restaurantServices.regroupChecks({
        tableId: a.tableId,
        checks: views(a.checkId),
        plan: {
          kind: 'accounts',
          accounts: [
            { checkId: a.checkId, saleItemIds: [a.itemIds[0]!] },
            { checkId: null, saleItemIds: [a.itemIds[1]!] },
          ],
        },
      });
      return giveToCashier(result.checks[1]!.saleId);
    },
  ],
  [
    'una precuenta impresa antes de guardar los platos en la auditoría',
    async () => {
      const a = await seat([line(await dish())]);
      await printPrecheck(a);
      forgetPrintedDishes(a.tableId);
      return a.saleId;
    },
  ],
  [
    'la fracción de un plato compartido listo',
    async () => {
      const a = await seat([line(await dish())]);
      await cook(a.itemIds[0]!, 'ready');
      return (await splitDish(a, a.itemIds[0]!)).saleId;
    },
  ],
  [
    'la fracción de una cuenta lista dividida en partes iguales',
    async () => {
      const a = await seat([line(await dish())]);
      await cook(a.itemIds[0]!, 'ready');
      return (await splitEqually(a))[1]!.saleId;
    },
  ],
  [
    'la fracción de una fracción',
    async () => {
      const a = await seat([line(await dish())]);
      await cook(a.itemIds[0]!, 'ready');
      const half = (await splitEqually(a))[1]!;
      return (await splitDish(half, half.itemIds[0]!)).saleId;
    },
  ],
  [
    'una fracción cuya cuenta de origen ya se descartó',
    async () => {
      const a = await seat([line(await dish())]);
      await cook(a.itemIds[0]!, 'ready');
      const [first, second] = await splitEqually(a);
      await as(admin).sales.discardDraft({ saleId: first!.saleId, reason: REASON });
      expect(kitchenLine(a.itemIds[0]!).status).toBe('voided');
      return second!.saleId;
    },
  ],
  [
    'una fracción sin origen registrado',
    async () => {
      const a = await seat([line(await dish())]);
      await cook(a.itemIds[0]!, 'ready');
      const half = (await splitEqually(a))[1]!;
      forgetFragmentLinks();
      return half.saleId;
    },
  ],
  [
    'una fracción sin origen registrado que se dividió de nuevo',
    async () => {
      const a = await seat([line(await dish())]);
      await cook(a.itemIds[0]!, 'ready');
      const half = (await splitEqually(a))[1]!;
      forgetFragmentLinks();
      return (await splitDish(half, half.itemIds[0]!)).saleId;
    },
  ],
  [
    'un plato listo que pasó a otra cuenta',
    async () => {
      const a = await seat([line(await dish()), line(await dish())]);
      await cook(a.itemIds[1]!, 'ready');
      const result = await as(manager).restaurantServices.regroupChecks({
        tableId: a.tableId,
        checks: views(a.checkId),
        plan: {
          kind: 'accounts',
          accounts: [
            { checkId: a.checkId, saleItemIds: [a.itemIds[0]!] },
            { checkId: null, saleItemIds: [a.itemIds[1]!] },
          ],
        },
      });
      return giveToCashier(result.checks[1]!.saleId);
    },
  ],
  [
    'una comanda heredada lista',
    async () => {
      const a = await seat([line(await dish())]);
      downgradeToLegacy(a.saleId, 'ready');
      return a.saleId;
    },
  ],
  [
    'una comanda heredada lista que la cocina devolvió a pendiente',
    async () => {
      const a = await seat([line(await dish())]);
      const orderId = downgradeToLegacy(a.saleId, 'ready');
      const { version } = db.select().from(kdsOrders).where(eq(kdsOrders.id, orderId)).get()!;
      await as(cashier).kds.recall({ id: orderId, expectedVersion: version });
      return a.saleId;
    },
  ],
];

describe('descartar una cuenta preparada', () => {
  it.each(PREPARED_SIGNALS)('exige aprobación al cajero con %s', async (_name, prepare) => {
    const saleId = await prepare();
    const before = worldOf(saleId);
    await expect(as(cashier).sales.discardDraft({ saleId })).rejects.toMatchObject(
      errorCode('MANAGER_APPROVAL_REQUIRED')
    );
    expect(worldOf(saleId)).toEqual(before);
    expect(await as(cashier).sales.previewDiscard({ saleId })).toMatchObject({
      controlled: true,
      approval: { required: true, reason: 'role' },
    });
  });

  it('descuenta el plato como merma al mismo costo, con aprobador y motivo', async () => {
    const productId = await dish();
    const poolsBefore = pools(productId);
    const a = await seat([line(productId, 2)]);
    await cook(a.itemIds[0]!, 'ready');
    const poolsReserved = pools(productId);
    expect(poolsReserved).not.toEqual(poolsBefore);

    const requestId = await approvedRequest(a.saleId);
    await as(cashier).sales.discardDraft({ saleId: a.saleId, approvalRequestId: requestId });

    expect(onHand(productId)).toBe(48);
    expect(pools(productId)).toEqual(poolsReserved);
    const [returned, wasted] = movementsOf(productId).slice(-2);
    expect(returned).toMatchObject({ type: 'return', previousStock: 48, newStock: 50 });
    expect(wasted).toMatchObject({
      type: 'adjustment',
      quantity: 2,
      previousStock: 50,
      newStock: 48,
      reference: `sale-discard:${a.saleId}`,
      inventoryValueDeltaCents: -returned!.inventoryValueDeltaCents!,
      cogsValueDeltaCents: -returned!.cogsValueDeltaCents!,
    });
    expect(wasted!.notes).toContain(REASON);
    const shrinkage = computeProfitInventoryShrinkage(db, {
      tenantId,
      siteId,
      fromDate: new Date(Date.now() - DAY_MS).toISOString(),
      toDate: new Date(Date.now() + DAY_MS).toISOString(),
      commercialRevenue: 0,
      commercialGrossProfit: 0,
    });
    expect(JSON.stringify(shrinkage)).toContain(productId);

    expect(
      db
        .select()
        .from(managerApprovalRequests)
        .where(eq(managerApprovalRequests.id, requestId))
        .get()?.status
    ).toBe('consumed');
    const audit = discardAudit(a.saleId)!;
    expect(audit.before).toMatchObject({ total: 200 });
    expect(audit.metadata).toMatchObject({
      controlled: true,
      reason: REASON,
      reversedItems: 0,
      writtenOffItems: 1,
      approverId: manager.id,
      approvalRequestId: requestId,
      kitchen: [{ saleItemId: a.itemIds[0], quantity: 2, prepared: true }],
    });
  });

  it('un motivo que menciona un daño no cambia la causa de la merma', async () => {
    const productId = await dish();
    const a = await seat([line(productId)]);
    await cook(a.itemIds[0]!, 'ready');
    const reason = 'Datáfono dañado, el cliente se fue';
    await as(manager).sales.discardDraft({ saleId: a.saleId, reason });
    const report = computeProfitInventoryShrinkage(db, {
      tenantId,
      siteId,
      fromDate: new Date(Date.now() - DAY_MS).toISOString(),
      toDate: new Date(Date.now() + DAY_MS).toISOString(),
      commercialRevenue: 0,
      commercialGrossProfit: 0,
    });
    expect(movementsOf(productId).at(-1)!.notes).toContain(reason);
    expect(report.byReason.find(entry => entry.reason === 'damage')?.movementCount ?? 0).toBe(0);
  });

  it('devuelve al inventario solo lo que no se preparó', async () => {
    const [cooked, untouched, bread] = [await dish(), await dish(), await dish()];
    const combo = await dish({ tracksStock: false, stock: 0 });
    await as(admin).products.setBundleComponents({
      productId: combo,
      components: [{ componentProductId: bread, quantity: 2 }],
    } as never);
    const cheese = await dish();
    const extra = await as(manager).restaurantModifiers.save({
      siteId,
      expectedVersion: 0,
      name: `Queso ${nanoid(4)}`,
      unitPriceDelta: 0,
      maxQuantity: 3,
      requiresManager: false,
      isActive: true,
      bomComponents: [{ componentProductId: cheese, quantity: 0.25 }],
    });
    const modifiers = [
      {
        catalogId: extra.id,
        catalogVersion: extra.version,
        name: extra.name,
        quantity: 1,
        unitPriceDelta: 0,
      },
    ] as never[];
    const a = await seat([
      { ...line(cooked), modifiers },
      { ...line(untouched), modifiers },
      line(combo),
      line(cooked, 3),
    ]);
    const cookedIds = itemsOf(a.saleId)
      .filter(item => item.productId === cooked || item.productId === combo)
      .map(item => item.id);
    for (const id of cookedIds) await cook(id, 'ready');

    await as(manager).sales.discardDraft({ saleId: a.saleId, reason: REASON });

    expect(onHand(cooked)).toBe(46);
    expect(onHand(untouched)).toBe(50);
    expect(onHand(bread)).toBe(48);
    expect(onHand(cheese)).toBeCloseTo(49.75, 6);
    for (const productId of [cooked, untouched, bread, cheese]) {
      const rows = movementsOf(productId).filter(row => row.type !== 'sale');
      for (const [index, row] of rows.entries()) {
        if (index > 1) expect(row.previousStock).toBe(rows[index - 1]!.newStock);
      }
      expect(rows.at(-1)!.newStock).toBe(onHand(productId));
    }
  });

  it.each([1, 2])(
    'no reactiva el lote de una línea preparada (%i líneas en la cuenta)',
    async lines => {
      const productId = await dish({ stock: 0 });
      const otherId = await dish({ stock: 0 });
      const lotIds = new Map<string, string>();
      const now = new Date().toISOString();
      for (const id of [productId, otherId]) {
        const lotId = nanoid();
        lotIds.set(id, lotId);
        db.update(products).set({ tracksLots: true }).where(eq(products.id, id)).run();
        db.insert(inventoryBalances)
          .values({ id: nanoid(), tenantId, siteId, productId: id, onHand: 10 })
          .onConflictDoUpdate({
            target: [
              inventoryBalances.tenantId,
              inventoryBalances.siteId,
              inventoryBalances.productId,
            ],
            set: { onHand: 10 },
          })
          .run();
        db.insert(inventoryLots)
          .values({
            id: lotId,
            tenantId,
            siteId,
            productId: id,
            lotNumber: nanoid(5),
            expiresAt: new Date(Date.now() + 30 * DAY_MS).toISOString(),
            onHand: 10,
            unitCost: 40,
            status: 'active',
            receivedAt: now,
            createdAt: now,
            updatedAt: now,
          })
          .run();
      }
      const a = await seat([line(productId), ...(lines === 2 ? [line(otherId)] : [])]);
      const cooked = itemsOf(a.saleId).find(item => item.productId === productId)!;
      await cook(cooked.id, 'ready');
      await as(manager).sales.discardDraft({ saleId: a.saleId, reason: REASON });

      const lotOnHand = (id: string) =>
        db
          .select()
          .from(inventoryLots)
          .where(eq(inventoryLots.id, lotIds.get(id)!))
          .get()!.onHand;
      expect([lotOnHand(productId), onHand(productId)]).toEqual([9, 9]);
      expect([lotOnHand(otherId), onHand(otherId)]).toEqual([10, 10]);
      expect(
        db.select().from(saleItemLots).where(eq(saleItemLots.saleItemId, cooked.id)).all()
      ).toHaveLength(1);
      expect(movementsOf(productId).at(-1)).toMatchObject({
        type: 'adjustment',
        cogsValueDeltaCents: -4000,
      });
    }
  );

  it('con solo la precuenta impresa pide aprobación y devuelve todo el inventario', async () => {
    const productId = await dish();
    const a = await seat([line(productId)]);
    await printPrecheck(a);
    await as(cashier).sales.discardDraft({
      saleId: a.saleId,
      approvalRequestId: await approvedRequest(a.saleId),
    });
    expect(onHand(productId)).toBe(50);
    expect(discardAudit(a.saleId)?.metadata).toMatchObject({
      precheckPrinted: true,
      reversedItems: 1,
      writtenOffItems: 0,
    });
  });
});

describe('descartes que siguen siendo libres para el cajero', () => {
  const FREE_CASES: Array<[string, () => Promise<string>]> = [
    [
      'un carrito sin mesa',
      async () => {
        const draft = await as(cashier).sales.create({
          items: [
            {
              productId: await dish(),
              unitId,
              quantity: 1,
              unitPrice: 100,
              discount: 0,
              taxRate: 0,
            },
          ],
          paymentMethod: 'cash',
          paymentStatus: 'pending',
          amountReceived: 0,
          discountAmount: 0,
          status: 'draft',
        });
        return draft.id;
      },
    ],
    ['un plato enviado que nadie tocó', async () => (await seat([line(await dish())])).saleId],
    [
      'una comanda todavía en cola',
      async () => {
        const a = await seat([line(await paperDish())]);
        setComanda(a.itemIds[0]!, { status: 'queued' });
        return a.saleId;
      },
    ],
    [
      'una comanda que nunca llegó a la impresora',
      async () => {
        const a = await seat([line(await paperDish())]);
        setComanda(a.itemIds[0]!, failedWith('DEVICE_OFFLINE'));
        return a.saleId;
      },
    ],
    [
      'una comanda que siempre encontró la impresora apagada',
      async () => {
        const a = await seat([line(await paperDish())]);
        const id = a.itemIds[0]!;
        await attemptComanda(id, transportError('DEVICE_OFFLINE'));
        await attemptComanda(id, transportError('DEVICE_TIMEOUT'));
        await as(admin).peripherals.retryHardwareOutbox({ id: comandaOf(id).id });
        await attemptComanda(id, transportError('DEVICE_OFFLINE'));
        return a.saleId;
      },
    ],
    [
      'una comanda cuya impresora de la sede quedó mal configurada',
      async () => {
        const a = await seat([line(await paperDish('site_printer'))]);
        const write = vi.fn(async () => {});
        sitePrinter({ channel: 'tcp', host: '8.8.8.8', port: 9100 });
        await attemptComanda(a.itemIds[0]!, write, 'dead_letter');
        expect(write).not.toHaveBeenCalled();
        expect(comandaOf(a.itemIds[0]!).lastError).toMatchObject({ errorCode: 'INVALID_CONFIG' });
        return a.saleId;
      },
    ],
    [
      'un producto que no pasa por la cocina',
      async () => {
        const productId = await dish();
        await as(manager).kds.saveRoutingRule({
          siteId,
          targetKind: 'product',
          targetId: productId,
          route: 'exclude',
          stationId: null,
          expectedRuleId: null,
          expectedVersion: 0,
        });
        return (await seat([line(productId)])).saleId;
      },
    ],
    [
      'la fracción de un plato pendiente junto a otro igual ya listo',
      async () => {
        const productId = await dish();
        const a = await seat([line(productId), line(productId)]);
        await cook(a.itemIds[0]!, 'ready');
        return (await splitDish(a, a.itemIds[1]!)).saleId;
      },
    ],
    [
      'una cuenta vecina que no salió en la precuenta',
      async () => {
        const a = await seat([line(await dish())]);
        const b = await seat([line(await dish())], a.tableId);
        await printPrecheck(a, a.checkId);
        return b.saleId;
      },
    ],
    [
      'la segunda parte de una división cuando solo se imprimió la primera',
      async () => {
        const [first, second] = await splitEqually(await seat([line(await dish())]));
        await wait();
        await printPrecheck(first!, first!.checkId);
        return second!.saleId;
      },
    ],
    [
      'la segunda parte de una división cuando el reloj se atrasó antes de imprimir la primera',
      async () => {
        const [first, second] = await splitEqually(await seat([line(await dish())]));
        auditedWithFastClock('restaurant_check.split_equal');
        await printPrecheck(first!, first!.checkId);
        return second!.saleId;
      },
    ],
    [
      'una mesa cuya visita anterior tuvo precuenta',
      async () => {
        const a = await seat([line(await dish())]);
        await printPrecheck(a);
        forgetPrintedDishes(a.tableId);
        await as(admin).sales.discardDraft({ saleId: a.saleId, reason: REASON });
        await wait();
        return (await seat([line(await dish())], a.tableId)).saleId;
      },
    ],
    [
      'una comanda heredada pendiente',
      async () => {
        const a = await seat([line(await dish())]);
        downgradeToLegacy(a.saleId, 'pending');
        return a.saleId;
      },
    ],
  ];

  it.each(FREE_CASES)('%s', async (_name, prepare) => {
    const saleId = await prepare();
    expect(await as(cashier).sales.previewDiscard({ saleId })).toMatchObject({
      controlled: false,
      preparedLines: [],
      approval: { required: false },
    });
    await as(cashier).sales.discardDraft({ saleId });
    expect(discardAudit(saleId)?.metadata).toMatchObject({ controlled: false, writtenOffItems: 0 });
  });

  it('cuenta lo que hizo la cocina aunque el módulo se haya apagado después', async () => {
    const a = await seat([line(await dish())]);
    await cook(a.itemIds[0]!, 'ready');
    const tenant = db.select().from(tenants).where(eq(tenants.id, tenantId)).get()!;
    const settings = tenant.settings as { modules: Record<string, boolean> };
    const setKds = (kds: boolean) =>
      db
        .update(tenants)
        .set({ settings: { ...settings, modules: { ...settings.modules, kds } } as never })
        .where(eq(tenants.id, tenantId))
        .run();
    setKds(false);
    try {
      expect((await as(cashier).sales.previewDiscard({ saleId: a.saleId })).controlled).toBe(true);
      const unsent = await seat([line(await dish())]);
      await as(cashier).sales.discardDraft({ saleId: unsent.saleId });
    } finally {
      setKds(true);
    }
  });
});

describe('la aprobación queda atada a la cuenta', () => {
  it('se rechaza si la cuenta creció, y la nueva solicitud cancela la anterior', async () => {
    const a = await seat([line(await dish())]);
    await cook(a.itemIds[0]!, 'ready');
    const stale = await approvedRequest(a.saleId);
    const addRound = async () =>
      as(cashier).restaurantServices.addRound({
        tableId: a.tableId,
        checkId: a.checkId,
        expectedCheckVersion: checkVersion(a.checkId),
        diners: [],
        items: [line(await dish())],
      });
    await addRound();
    await expect(
      as(cashier).sales.discardDraft({ saleId: a.saleId, approvalRequestId: stale })
    ).rejects.toMatchObject(errorCode('MANAGER_APPROVAL_MISMATCH'));

    const second = await requestDiscard(a.saleId);
    expect(second.summary).toMatchObject({ amount: 200 });
    expect((await requestDiscard(a.saleId)).id).toBe(second.id);
    await addRound();
    const third = await requestDiscard(a.saleId);
    expect(third.summary).toMatchObject({ amount: 300 });

    const rows = new Map(
      db
        .select()
        .from(managerApprovalRequests)
        .where(eq(managerApprovalRequests.resourceId, a.saleId))
        .all()
        .map(row => [row.id, row.status])
    );
    // The approved one was no longer pending: it stays as decided.
    expect(rows).toEqual(
      new Map([
        [stale, 'approved'],
        [second.id, 'cancelled'],
        [third.id, 'pending'],
      ])
    );
    const cancelled = db
      .select()
      .from(auditLogs)
      .where(eq(auditLogs.action, 'manager_approval.cancel'))
      .all()
      .map(row => row.resourceId);
    expect(cancelled).toContain(second.id);
    expect(cancelled).not.toContain(stale);

    await decide(third.id);
    await as(cashier).sales.discardDraft({ saleId: a.saleId, approvalRequestId: third.id });
  });

  it('conserva el motivo aprobado aunque el cajero envíe otro al confirmar', async () => {
    const productId = await dish();
    const a = await seat([line(productId)]);
    await cook(a.itemIds[0]!, 'ready');
    await as(cashier).sales.discardDraft({
      saleId: a.saleId,
      approvalRequestId: await approvedRequest(a.saleId),
      reason: 'Otro motivo que nadie aprobó',
    });
    expect(discardAudit(a.saleId)?.metadata).toMatchObject({ reason: REASON });
    expect(movementsOf(productId).at(-1)!.notes).toMatch(new RegExp(`: ${REASON}$`));
  });

  it('no sirve para otra cuenta ni se puede usar dos veces', async () => {
    const [a, b] = [await seat([line(await dish())]), await seat([line(await dish())])];
    await cook(a.itemIds[0]!, 'ready');
    await cook(b.itemIds[0]!, 'ready');
    const requestId = await approvedRequest(a.saleId);
    await expect(
      as(cashier).sales.discardDraft({ saleId: b.saleId, approvalRequestId: requestId })
    ).rejects.toMatchObject(errorCode('MANAGER_APPROVAL_MISMATCH'));
    await as(cashier).sales.discardDraft({ saleId: a.saleId, approvalRequestId: requestId });
    await expect(
      as(cashier).sales.discardDraft({ saleId: a.saleId, approvalRequestId: requestId })
    ).rejects.toMatchObject(errorCode('SALE_DRAFT_REQUIRED'));
  });

  it('vuelve a revisar la cocina al confirmar, no al abrir el diálogo', async () => {
    const a = await seat([line(await dish())]);
    expect((await as(cashier).sales.previewDiscard({ saleId: a.saleId })).controlled).toBe(false);
    await cook(a.itemIds[0]!, 'ready');
    await expect(as(cashier).sales.discardDraft({ saleId: a.saleId })).rejects.toMatchObject(
      errorCode('MANAGER_APPROVAL_REQUIRED')
    );
  });

  it('avisa antes de pedir la aprobación a quien no podría descartar la cuenta', async () => {
    const a = await seat([line(await dish())]);
    await cook(a.itemIds[0]!, 'ready');
    const previewAs = (who: Person) => as(who).sales.previewDiscard({ saleId: a.saleId });
    const denied = errorCode('SALE_SUSPEND_OWNERSHIP_REQUIRED');

    // Created by one cashier and parked again by another: only the second one owns it.
    await as(otherCashier).sales.resume({ saleId: a.saleId });
    await as(otherCashier).sales.suspend({ saleId: a.saleId });
    await expect(previewAs(cashier)).rejects.toMatchObject(denied);
    await expect(requestDiscard(a.saleId)).rejects.toMatchObject(denied);
    await expect(as(cashier).sales.discardDraft({ saleId: a.saleId })).rejects.toMatchObject(
      denied
    );
    await expect(previewAs(otherCashier)).resolves.toMatchObject({ controlled: true });

    // An active claim belongs to one till, so the same cashier at another one cannot discard it.
    await as(otherCashier).sales.resume({ saleId: a.saleId });
    const otherTill = await person('cashier', otherCashier.id);
    await expect(previewAs(otherTill)).rejects.toMatchObject(denied);
    await expect(requestDiscard(a.saleId, otherTill)).rejects.toMatchObject(denied);
    await expect(requestDiscard(a.saleId, otherCashier)).resolves.toMatchObject({
      status: 'pending',
    });
  });

  it('la solicitud toma los datos de la cuenta y respeta su privacidad y su sede', async () => {
    const a = await seat([line(await dish())]);
    const request = await requestDiscard(a.saleId);
    const { saleNumber } = db.select().from(sales).where(eq(sales.id, a.saleId)).get()!;
    expect(request.summary).toMatchObject({ label: saleNumber, amount: 100 });
    expect(request.summary.currencyCode).not.toBe('USD');
    const queue = await as(manager).managerApprovals.queue({ limit: 50 });
    expect(queue.items.map(item => item.id)).toContain(request.id);

    const retail = await as(cashier).sales.create({
      items: [
        { productId: await dish(), unitId, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 },
      ],
      paymentMethod: 'cash',
      paymentStatus: 'pending',
      amountReceived: 0,
      discountAmount: 0,
      status: 'draft',
    });
    await as(cashier).sales.suspend({ saleId: retail.id });
    await expect(requestDiscard(retail.id, otherCashier)).rejects.toMatchObject({
      code: 'FORBIDDEN',
    });
    await expect(requestDiscard(a.saleId, manager, otherSiteId)).rejects.toMatchObject(
      errorCode('MANAGER_APPROVAL_MISMATCH')
    );
  });
});

describe('gerentes, límites del turno y sedes', () => {
  it('el gerente descarta con motivo y sin aprobación', async () => {
    const a = await seat([line(await dish())]);
    await cook(a.itemIds[0]!, 'ready');
    expect(await as(manager).sales.previewDiscard({ saleId: a.saleId })).toMatchObject({
      controlled: true,
      approval: { required: false },
    });
    for (const reason of [undefined, '  x ']) {
      await expect(
        as(manager).sales.discardDraft({ saleId: a.saleId, reason })
      ).rejects.toMatchObject(errorCode('SALE_DISCARD_REASON_REQUIRED'));
    }
    await as(manager).sales.discardDraft({ saleId: a.saleId, reason: REASON });
    expect(discardAudit(a.saleId)?.metadata).toMatchObject({ approverId: null, reason: REASON });
  });

  it('anulaciones y descartes controlados comparten el límite; los libres no lo gastan', async () => {
    const lead = await person('manager');
    const drawerId = openDrawer(lead);
    configurePolicies('manager', { enabled: true, maxCount: 1, maxAmount: 100_000 });
    try {
      const free = await seat([line(await dish())]);
      await as(lead).sales.discardDraft({ saleId: free.saleId });
      const [first, second] = [await seat([line(await dish())]), await seat([line(await dish())])];
      await cook(first.itemIds[0]!, 'ready');
      await cook(second.itemIds[0]!, 'ready');
      await as(lead).sales.discardDraft({ saleId: first.saleId, reason: REASON });
      expect(discardAudit(first.saleId)?.metadata).toMatchObject({
        lossPreventionCashSessionId: drawerId,
      });
      expect(triggersOf(first.saleId)).toEqual([]);

      await expect(
        as(lead).sales.discardDraft({ saleId: second.saleId, reason: REASON })
      ).rejects.toMatchObject(errorCode('MANAGER_APPROVAL_REQUIRED'));
      expect(triggersOf(second.saleId)).toEqual([
        expect.objectContaining({
          after: expect.objectContaining({
            requiredAction: 'sale_discard',
            approvalProvided: false,
          }),
          metadata: expect.objectContaining({ kind: 'shift_void_limit', siteId, currentCount: 1 }),
        }),
      ]);

      const request = await requestDiscard(second.saleId, lead);
      await decide(request.id, lead);
      await as(lead).sales.discardDraft({
        saleId: second.saleId,
        approvalRequestId: request.id,
      });
      expect(triggersOf(second.saleId)).toHaveLength(2);
      const alerts = await as(admin).lossPrevention.listAlerts({ siteId, limit: 50 });
      expect(alerts.items.map(item => item.action)).toContain('sale_discard');
    } finally {
      resetPolicies();
    }
  });

  it('por encima del monto con doble aprobación pide dos aprobadores', async () => {
    configurePolicies('cashier', {}, 50);
    try {
      const a = await seat([line(await dish())]);
      await cook(a.itemIds[0]!, 'ready');
      const request = await requestDiscard(a.saleId);
      expect(request.requiredApprovals).toBe(2);
      expect(await decide(request.id)).toMatchObject({ status: 'pending' });
      expect(await decide(request.id, cashier, secondManager)).toMatchObject({
        status: 'approved',
      });
      await as(cashier).sales.discardDraft({ saleId: a.saleId, approvalRequestId: request.id });
    } finally {
      resetPolicies();
    }
  });

  it('una cuenta de otra sede solo exige cambiar de sede cuando hace falta aprobación', async () => {
    const [byAdmin, byManager, blocked] = [
      await seat([line(await dish())]),
      await seat([line(await dish())]),
      await seat([line(await dish())]),
    ];
    for (const a of [byAdmin, byManager, blocked]) await cook(a.itemIds[0]!, 'ready');
    await as(admin, '').sales.discardDraft({ saleId: byAdmin.saleId, reason: REASON });
    await as(manager, otherSiteId).sales.discardDraft({
      saleId: byManager.saleId,
      reason: REASON,
    });
    configurePolicies('manager', {}, 50);
    try {
      const elsewhere = as(manager, otherSiteId);
      await expect(
        elsewhere.sales.previewDiscard({ saleId: blocked.saleId })
      ).rejects.toMatchObject(errorCode('SALE_DISCARD_SITE_MISMATCH'));
      await expect(
        as(manager, otherSiteId).sales.discardDraft({ saleId: blocked.saleId, reason: REASON })
      ).rejects.toMatchObject(errorCode('SALE_DISCARD_SITE_MISMATCH'));
      expect(triggersOf(blocked.saleId)).toHaveLength(1);
    } finally {
      resetPolicies();
    }
  });

  it('la vista previa no revela borradores ajenos ni de otro negocio', async () => {
    const draft = await as(cashier).sales.create({
      items: [
        { productId: await dish(), unitId, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 },
      ],
      paymentMethod: 'cash',
      paymentStatus: 'pending',
      amountReceived: 0,
      discountAmount: 0,
      status: 'draft',
    });
    await expect(as(otherCashier).sales.previewDiscard({ saleId: draft.id })).rejects.toMatchObject(
      { code: 'FORBIDDEN' }
    );

    const foreignTenantId = nanoid();
    const now = new Date().toISOString();
    db.insert(tenants)
      .values({ id: foreignTenantId, name: 'Ajeno', slug: foreignTenantId, createdAt: now })
      .run();
    const context = admin.fresh();
    const foreigner = appRouter.createCaller({
      ...context,
      tenantId: foreignTenantId,
      user: { ...context.user!, tenantId: foreignTenantId },
      siteId: null,
    });
    await expect(foreigner.sales.previewDiscard({ saleId: draft.id })).rejects.toThrow();
  });
});

describe('cierre del día', () => {
  it('suma solo los descartes controlados y acepta cierres firmados sin ese dato', async () => {
    const controlled = db
      .select()
      .from(auditLogs)
      .where(eq(auditLogs.action, 'sale.discard'))
      .orderBy(desc(auditLogs.createdAt))
      .all()
      .filter(row => row.metadata?.controlled === true);
    const report = await computeComprehensiveDayCloseReport(db, {
      tenantId,
      date: calendarDayInTimeZone(new Date(), (await resolveTenantLocale(db, tenantId)).timezone),
    });
    expect(controlled.length).toBeGreaterThan(0);
    expect(report.adjustments.discards).toEqual({
      count: controlled.length,
      amount: controlled.reduce((sum, row) => sum + Number(row.before?.total), 0),
    });
    expect(report.sales.netRevenue).toBe(0);
    const { discards, ...adjustments } = report.adjustments;
    void discards;
    expect(
      comprehensiveDayCloseReportOutput.parse({ ...report, adjustments }).adjustments
    ).not.toHaveProperty('discards');
  });
});
