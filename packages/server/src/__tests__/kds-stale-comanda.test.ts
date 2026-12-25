/**
 * Kitchen comandas that outlive the lines they list: retries, copies, races,
 * manual retries and stale claims must never print a voided dish.
 */
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { and, asc, eq, inArray, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase, type DatabaseInstance } from '../db/index.js';
import {
  cashSessions,
  hardwareOutbox,
  inventoryBalances,
  kdsOrderLines,
  kdsOrders,
  kdsStations,
  products,
  restaurantTables,
  saleItems,
  sales,
  sites,
  tenants,
  unitXProduct,
  units,
  users,
} from '../db/schema.js';
import { reconcileKitchenSaleInTransaction } from '../application/kds/sale-lifecycle.js';
import { appRouter } from '../trpc/router.js';
import { registerDevice } from '../services/devices/devicesService.js';
import { countHardwareOutboxFailures } from '../services/operations/attention.js';
import {
  createHardwareWorker,
  setDefaultHardwareWorker,
  type HardwareOutboxPayload,
} from '../services/peripherals/hardware-worker.js';
import {
  __setEscPosTransportForTest,
  EscPosTransportError,
  type EscPosTransport,
} from '../services/peripherals/escpos/transport.js';
import { buildEscPosBytes } from '../services/peripherals/escpos/byte-builder.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';

type PrintPayload = Exclude<HardwareOutboxPayload, { kind: 'kick-drawer' }>;
type StationMode = 'tcp' | 'site_printer';

const MINUTE_MS = 60_000;

let server: PuntovivoServer;
let db: DatabaseInstance;
let tenantId: string;
let adminId: string;
let siteId: string;
let baseUnitId: string;
let fresh: ReturnType<typeof makeFreshContextFactory>;
let printer: FakePrinter;
let sequence = 0;

const as = (role: 'admin' | 'manager' | 'cashier') => appRouter.createCaller(fresh({ role }));

/** `doubt` writes the paper and then reports an error, like a printer that drops the link. */
class FakePrinter implements EscPosTransport {
  mode: 'ok' | 'offline' | 'doubt' = 'ok';
  papers: Uint8Array[] = [];
  beforeWrite: (() => void) | null = null;

  async write(bytes: Uint8Array): Promise<void> {
    this.beforeWrite?.();
    this.beforeWrite = null;
    if (this.mode === 'offline') {
      throw new EscPosTransportError('off', { kind: 'DEVICE_OFFLINE', message: 'off' });
    }
    this.papers.push(bytes);
    if (this.mode === 'doubt') {
      throw new EscPosTransportError('cut', { kind: 'PROTOCOL_ERROR', message: 'cut' });
    }
  }

  async close(): Promise<void> {}

  texts(): string[] {
    return this.papers.map(bytes => Buffer.from(bytes).toString('latin1'));
  }

  comandas(): string[] {
    return this.texts().filter(text => text.includes('COMANDA DE COCINA'));
  }

  voidTickets(): string[] {
    return this.texts().filter(text => text.includes('ANULACION'));
  }
}

async function createDish(name: string): Promise<string> {
  const id = nanoid();
  const amounts = {
    price: 30000,
    price2: 30000,
    price3: 30000,
  };
  await db.insert(products).values({
    id,
    tenantId,
    name,
    sku: `STALE-${nanoid(8)}`,
    ...amounts,
    cost: 10000,
    initialCost: 10000,
    taxRate: 0,
    minStock: 0,
    isActive: true,
  });
  await db.insert(unitXProduct).values({
    id: nanoid(),
    productId: id,
    unitId: baseUnitId,
    equivalence: 1,
    ...amounts,
    isBase: true,
  });
  await db
    .insert(inventoryBalances)
    .values({ id: nanoid(), tenantId, siteId, productId: id, onHand: 50 });
  return id;
}

/** One open check with two dishes routed to a station of its own. */
async function openCheck(options: {
  mode?: StationMode | 'none';
  copies?: number;
  paperWidth?: '58mm' | '80mm';
  characterSet?: 'cp437' | 'cp858';
  note?: string;
}): Promise<{
  saleId: string;
  stationId: string;
  tableId: string;
  steak: string;
  trout: string;
  orderId: string;
}> {
  sequence += 1;
  const { mode = 'tcp', copies = 1, paperWidth = '80mm', characterSet = 'cp858' } = options;
  const steak = `Churrasco ${sequence}`;
  const trout = `Trucha ${sequence}`;
  const station = await as('manager').kds.saveStation({
    siteId,
    code: `stale${sequence}`,
    name: `Parrilla ${sequence}`,
    isActive: true,
    position: sequence,
    expectedVersion: 0,
    ...(mode === 'none'
      ? {}
      : {
          printerConfig: {
            mode,
            ...(mode === 'tcp' ? { host: '192.168.1.55', port: 9100 } : {}),
            paperWidth,
            characterSet,
            copies,
          },
        }),
  });
  const items = [];
  for (const name of [steak, trout]) {
    const productId = await createDish(name);
    await as('manager').kds.saveRoutingRule({
      siteId,
      targetKind: 'product',
      targetId: productId,
      route: 'station',
      stationId: station.id,
      expectedRuleId: null,
      expectedVersion: 0,
    });
    items.push({
      productId,
      unitId: baseUnitId,
      quantity: 1,
      unitPrice: 30000,
      discount: 0,
      taxRate: 0,
      dinerClientId: 'seat-1',
      courseKey: 'main' as const,
      notes: options.note ?? `Nota de ${name}`,
      modifiers: [],
    });
  }
  const tableId = nanoid();
  await db.insert(restaurantTables).values({
    id: tableId,
    tenantId,
    siteId,
    name: `Mesa ${sequence}`,
    seatCount: 4,
    isActive: true,
  });
  const opened = await as('cashier').restaurantServices.openCheck({
    tableId,
    guestCount: 1,
    priceTier: 1,
    diners: [{ clientId: 'seat-1', seatNumber: 1 }],
    items,
  });
  const order = db.select().from(kdsOrders).where(eq(kdsOrders.saleId, opened.id)).get()!;
  return { saleId: opened.id, stationId: station.id, tableId, steak, trout, orderId: order.id };
}

const payloadOf = (row: typeof hardwareOutbox.$inferSelect) =>
  row.payload as unknown as PrintPayload;

function jobs(orderId: string, ticketKind: 'order' | 'void') {
  return db
    .select()
    .from(hardwareOutbox)
    .where(eq(hardwareOutbox.tenantId, tenantId))
    .orderBy(asc(hardwareOutbox.idempotencyKey))
    .all()
    .filter(row => payloadOf(row).orderId === orderId && payloadOf(row).ticketKind === ticketKind);
}

const statuses = (orderId: string, ticketKind: 'order' | 'void') =>
  jobs(orderId, ticketKind).map(row => row.status);

function patchComandas(orderId: string, patch: Partial<typeof hardwareOutbox.$inferInsert>): void {
  for (const job of jobs(orderId, 'order')) {
    db.update(hardwareOutbox).set(patch).where(eq(hardwareOutbox.id, job.id)).run();
  }
}

function corruptLines(orderId: string): void {
  db.run(sql`UPDATE kds_order_lines SET modifiers = '{' WHERE order_id = ${orderId}`);
}

function voidSale(saleId: string): void {
  db.transaction(
    tx =>
      reconcileKitchenSaleInTransaction(
        tx,
        { tenantId, siteId, actorId: adminId },
        saleId,
        'discard'
      ),
    { behavior: 'immediate' }
  );
}

/** Voids one dish the way the product does it: split it to a child check and discard that. */
async function voidDish(saleId: string, name: string): Promise<void> {
  const item = db
    .select({ id: saleItems.id })
    .from(saleItems)
    .innerJoin(products, eq(products.id, saleItems.productId))
    .where(and(eq(saleItems.saleId, saleId), eq(products.name, name)))
    .get()!;
  const split = await as('manager').sales.splitDraft({
    sourceSaleId: saleId,
    saleItemIds: [item.id],
    tableId: null,
    label: 'aparte',
  });
  voidSale(split.created.id);
}

const tableChecks = async (tableId: string) =>
  (await as('cashier').restaurantServices.getTableState({ tableId })).checks;

/** Splits every dish of the only check; the first share keeps the kitchen lines. */
async function splitInTwo(tableId: string): Promise<string[]> {
  const [check] = await tableChecks(tableId);
  const split = await as('cashier').restaurantServices.splitEqual({
    tableId,
    checkId: check!.id,
    expectedCheckVersion: check!.version,
    parts: 2,
  });
  return split.checks.map(share => share.saleId);
}

/** Shares one dish between two checks; `keep` leaves the first half where it was. */
async function shareDish(tableId: string, saleId: string, name: string, keep: boolean) {
  const checks = await tableChecks(tableId);
  const source = checks.find(check => check.saleId === saleId)!;
  const line = source.lines.find(candidate => candidate.productName === name)!;
  const split = await as('cashier').restaurantServices.splitSharedLine({
    tableId,
    checks: checks.map(check => ({ checkId: check.id, version: check.version })),
    saleItemId: line.saleItemId,
    targetCheckIds: [keep ? source.id : null, null],
  });
  const known = new Set(checks.map(check => check.saleId));
  return split.checks.map(share => share.saleId).filter(id => !known.has(id));
}

const discard = (saleId: string) => as('manager').sales.discardDraft({ saleId });

/** What a discard does to the kitchen, without the policies that only the command applies. */
async function cancelCheck(saleId: string) {
  db.update(sales).set({ status: 'cancelled' }).where(eq(sales.id, saleId)).run();
  voidSale(saleId);
}

async function voidPaid(saleId: string) {
  db.update(sales)
    .set({ status: 'completed', paymentStatus: 'paid', suspendedAt: null })
    .where(eq(sales.id, saleId))
    .run();
  return as('admin').sales.void({ id: saleId, reason: 'Error de cobro' });
}

/** What reached the paper, in order. */
const papers = () =>
  printer.texts().map(text => (text.includes('ANULACION') ? 'ANULACION' : 'COMANDA'));

async function drain(): Promise<void> {
  const worker = createHardwareWorker({ db });
  for (let i = 0; i < 20; i += 1) {
    if (!(await worker.tickOnce(tenantId)).processed) return;
  }
}

async function attempt(mode: FakePrinter['mode']): Promise<void> {
  printer.mode = mode;
  await drain();
}

function advance(ms: number): void {
  vi.useFakeTimers({ toFake: ['Date'], now: Date.now() + ms });
}

async function reconnect(): Promise<void> {
  advance(MINUTE_MS + 1000);
  await attempt('ok');
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
  // The background worker would take the jobs and open real connections.
  setDefaultHardwareWorker(null);
  db = getDatabase();
  const tenant = db.select().from(tenants).get()!;
  tenantId = tenant.id;
  const admin = db.select().from(users).where(eq(users.tenantId, tenantId)).get()!;
  adminId = admin.id;
  siteId = db.select().from(sites).where(eq(sites.tenantId, tenantId)).get()!.id;
  baseUnitId = db.select().from(units).where(eq(units.tenantId, tenantId)).get()!.id;
  const settings = (tenant.settings ?? {}) as Record<string, unknown>;
  db.update(tenants)
    .set({
      settings: {
        ...settings,
        timezone: 'America/Bogota',
        modules: {
          ...((settings.modules as Record<string, unknown> | undefined) ?? {}),
          'dine-in': true,
          kds: true,
        },
      },
    })
    .where(eq(tenants.id, tenantId))
    .run();
  const device = await registerDevice(db, {
    tenantId,
    userId: adminId,
    kind: 'web',
    name: 'Stale comanda test',
    authorityRole: 'authority_node',
    pairedSiteId: siteId,
  });
  fresh = makeFreshContextFactory({
    db,
    serverApp: server.app,
    tenantId,
    userId: adminId,
    email: admin.email,
    deviceId: device.deviceId,
    siteId,
  });
  db.insert(cashSessions)
    .values({
      id: nanoid(),
      tenantId,
      siteId,
      cashierId: adminId,
      registerName: 'Caja',
      openingFloat: 500000,
      openingCountDenominations: [],
      expectedBalance: 500000,
      status: 'open',
      openedAt: new Date().toISOString(),
    })
    .run();
  await as('admin').peripherals.register({
    siteId,
    kind: 'printer',
    driver: 'escpos',
    config: { channel: 'mock' },
  });
});

beforeEach(() => {
  db.delete(hardwareOutbox).run();
  printer = new FakePrinter();
  __setEscPosTransportForTest(printer);
});

afterEach(() => {
  vi.useRealTimers();
  __setEscPosTransportForTest(null);
});

afterAll(async () => {
  await server.close();
});

describe.each<StationMode>(['tcp', 'site_printer'])('comanda de una estación %s', mode => {
  it('no imprime nada si la cuenta se anuló antes de recuperar la impresora', async () => {
    const check = await openCheck({ mode });
    await attempt('offline');
    expect(await countHardwareOutboxFailures(db, tenantId)).toBe(1);

    await as('manager').sales.discardDraft({ saleId: check.saleId });

    expect(statuses(check.orderId, 'order')).toEqual(['cancelled']);
    expect(statuses(check.orderId, 'void')).toEqual([]);
    expect(await countHardwareOutboxFailures(db, tenantId)).toBe(0);
    await reconnect();
    expect(printer.papers).toHaveLength(0);
  });

  it('imprime en todas las copias solo los platos vigentes y luego anula solo el resto', async () => {
    const check = await openCheck({ mode, copies: 2 });
    await attempt('offline');

    await voidDish(check.saleId, check.steak);

    expect(statuses(check.orderId, 'void')).toEqual([]);
    await reconnect();
    expect(printer.comandas()).toHaveLength(2);
    for (const paper of printer.comandas()) {
      expect(paper).toContain(check.trout);
      expect(paper).toContain(`Nota de ${check.trout}`);
      expect(paper).toContain('Mesero: ');
      expect(paper).not.toContain(check.steak);
      expect(paper).not.toContain('IMPRESION TARDIA');
    }

    voidSale(check.saleId);
    await drain();
    expect(printer.voidTickets()).toHaveLength(2);
    for (const paper of printer.voidTickets()) {
      expect(paper).toContain(`ANULAR 1 x ${check.trout}`);
      expect(paper).not.toContain(check.steak);
    }
  });

  it('conserva la anulación y cancela la comanda si se anula durante un intento que falla', async () => {
    const check = await openCheck({ mode });
    printer.mode = 'offline';
    printer.beforeWrite = () => voidSale(check.saleId);
    await drain();
    expect(statuses(check.orderId, 'order')).toEqual(['retrying']);

    await reconnect();

    expect(printer.voidTickets()).toHaveLength(1);
    expect(printer.comandas()).toHaveLength(0);
    expect(statuses(check.orderId, 'order')).toEqual(['cancelled']);
  });

  it('avisa que la comanda sale tarde y conserva la hora del pedido', async () => {
    const check = await openCheck({ mode });
    const [stored] = jobs(check.orderId, 'order');
    const time = new Intl.DateTimeFormat('en-GB', {
      timeZone: 'America/Bogota',
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
    }).format(new Date(stored!.createdAt));
    await attempt('offline');

    advance(11 * MINUTE_MS);
    await attempt('ok');

    const [paper] = printer.comandas();
    expect(paper).toContain('IMPRESION TARDIA');
    expect(paper).toContain('VERIFIQUE ANTES DE PREPARAR');
    expect(paper).toContain(`Hora: ${time}`);
    expect(paper!.indexOf(check.steak)).toBeLessThan(paper!.indexOf(check.trout));
    expect(paper).toContain(check.trout);
  });

  it('imprime los bytes guardados cuando nada cambió y no es tarde', async () => {
    const check = await openCheck({ mode });
    const stored = payloadOf(jobs(check.orderId, 'order')[0]!).escposBytes;
    await attempt('offline');
    advance(9 * MINUTE_MS);
    await attempt('ok');
    expect(printer.papers.map(bytes => Array.from(bytes))).toEqual([stored]);
  });
});

describe('plato compartido entre cuentas', () => {
  it.each([
    ['abierta', 'draft'],
    ['pagada', 'completed'],
  ] as const)('sale completo si queda otra parte %s', async (_, status) => {
    const check = await openCheck({});
    await attempt('offline');
    const [first, second] = await splitInTwo(check.tableId);
    db.update(sales).set({ status }).where(eq(sales.id, second!)).run();

    await discard(first!);

    expect(statuses(check.orderId, 'order')).toEqual(['retrying']);
    expect(statuses(check.orderId, 'void')).toEqual([]);
    await reconnect();
    expect(printer.papers).toHaveLength(1);
    expect(printer.comandas()[0]).toContain(`1 UND x ${check.steak}`);
    expect(printer.comandas()[0]).toContain(`1 UND x ${check.trout}`);
  });

  it('no sale si se descartan todas las partes', async () => {
    const check = await openCheck({});
    await attempt('offline');
    for (const saleId of await splitInTwo(check.tableId)) await discard(saleId);
    await reconnect();
    expect(printer.papers).toHaveLength(0);
    expect(statuses(check.orderId, 'order')).toEqual(['cancelled']);
  });

  it('sigue a una parte que se volvió a dividir y omite el plato que nadie comparte', async () => {
    const check = await openCheck({});
    await attempt('offline');
    const [holder, share] = await shareDish(check.tableId, check.saleId, check.steak, false);
    const [last] = await shareDish(check.tableId, share!, check.steak, true);
    expect(last).toBeDefined();

    for (const saleId of [holder!, share!, check.saleId]) await discard(saleId);

    await reconnect();
    expect(printer.papers).toHaveLength(1);
    expect(printer.comandas()[0]).toContain(`1 UND x ${check.steak}`);
    expect(printer.comandas()[0]).not.toContain(check.trout);
  });

  describe.each([
    ['descarta una cuenta abierta', cancelCheck],
    ['anula una cuenta pagada', voidPaid],
  ] as const)('si al final se %s', (_, releaseLast) => {
    it('avisa cuando la comanda salió después de descartar la primera parte', async () => {
      const check = await openCheck({});
      await attempt('offline');
      const [holder, last] = await splitInTwo(check.tableId);
      await cancelCheck(holder!);
      await reconnect();
      expect(papers()).toEqual(['COMANDA']);

      await releaseLast(last!);
      await drain();

      expect(papers()).toEqual(['COMANDA', 'ANULACION']);
      expect(printer.voidTickets()[0]).toContain(`ANULAR 1 x ${check.steak}`);
      expect(printer.voidTickets()[0]).toContain(`ANULAR 1 x ${check.trout}`);
    });

    it('avisa una sola vez, y no antes, cuando la comanda ya estaba impresa', async () => {
      const check = await openCheck({});
      await attempt('ok');
      const [holder, last] = await splitInTwo(check.tableId);
      await cancelCheck(holder!);
      await drain();
      expect(papers()).toEqual(['COMANDA']);

      await releaseLast(last!);
      await drain();
      expect(papers()).toEqual(['COMANDA', 'ANULACION']);
    });

    it('no imprime nada cuando la comanda nunca salió', async () => {
      const check = await openCheck({});
      await attempt('offline');
      const [holder, last] = await splitInTwo(check.tableId);
      await cancelCheck(holder!);
      await releaseLast(last!);
      expect(statuses(check.orderId, 'order')).toEqual(['cancelled']);
      await reconnect();
      expect(papers()).toEqual([]);
    });
  });

  it('avisa al descartar la última parte si el primer intento quedó en duda', async () => {
    const check = await openCheck({});
    await attempt('doubt');
    const [holder, last] = await splitInTwo(check.tableId);
    await cancelCheck(holder!);
    expect(statuses(check.orderId, 'void')).toEqual([]);

    await cancelCheck(last!);
    await reconnect();
    expect(papers()).toEqual(['COMANDA', 'ANULACION']);
    expect(statuses(check.orderId, 'order')).toEqual(['cancelled']);
  });

  it('imprime la segunda copia sin avisar mientras quede una parte', async () => {
    const check = await openCheck({ copies: 2 });
    await createHardwareWorker({ db }).tickOnce(tenantId);
    const [holder, last] = await splitInTwo(check.tableId);
    await cancelCheck(holder!);
    await reconnect();
    expect(papers()).toEqual(['COMANDA', 'COMANDA']);

    await cancelCheck(last!);
    await drain();
    expect(papers()).toEqual(['COMANDA', 'COMANDA', 'ANULACION', 'ANULACION']);
  });

  it('no avisa cuando se descarta primero la parte sin línea de cocina', async () => {
    const check = await openCheck({});
    await attempt('ok');
    const [holder, other] = await splitInTwo(check.tableId);
    await cancelCheck(other!);
    await drain();
    expect(papers()).toEqual(['COMANDA']);

    await cancelCheck(holder!);
    await drain();
    expect(papers()).toEqual(['COMANDA', 'ANULACION']);
  });

  it('avisa solo del plato que nadie comparte', async () => {
    const check = await openCheck({});
    await attempt('ok');
    const [last] = await shareDish(check.tableId, check.saleId, check.steak, true);
    await cancelCheck(check.saleId);
    await drain();
    expect(papers()).toEqual(['COMANDA', 'ANULACION']);
    expect(printer.voidTickets()[0]).toContain(`ANULAR 1 x ${check.trout}`);
    expect(printer.voidTickets()[0]).not.toContain(check.steak);

    await cancelCheck(last!);
    await drain();
    expect(printer.voidTickets()).toHaveLength(2);
    expect(printer.voidTickets()[1]).toContain(`ANULAR 1 x ${check.steak}`);
    expect(printer.voidTickets()[1]).not.toContain(check.trout);
  });

  it('avisa cuando la última parte venía de volver a dividir otra', async () => {
    const check = await openCheck({});
    await attempt('ok');
    const [holder, share] = await shareDish(check.tableId, check.saleId, check.steak, false);
    const [last] = await shareDish(check.tableId, share!, check.steak, true);
    for (const saleId of [holder!, share!]) await cancelCheck(saleId);
    await drain();
    expect(papers()).toEqual(['COMANDA']);

    await cancelCheck(last!);
    await drain();
    expect(papers()).toEqual(['COMANDA', 'ANULACION']);
  });

  describe('dividido antes de guardar el vínculo entre las partes', () => {
    const forgetLinks = () =>
      db.run(
        sql`UPDATE audit_logs SET metadata = json_remove(metadata, '$.fragments') WHERE action LIKE 'restaurant_check.split%'`
      );

    it('imprime el aviso y la comanda mientras pueda quedar una parte', async () => {
      const check = await openCheck({});
      await attempt('offline');
      const [holder] = await splitInTwo(check.tableId);
      forgetLinks();
      await discard(holder!);
      await reconnect();
      expect(papers()).toEqual(['ANULACION', 'COMANDA']);
      expect(printer.comandas()[0]).toContain(check.steak);
    });

    it('sigue a la parte que se volvió a dividir con vínculo', async () => {
      const check = await openCheck({});
      await attempt('offline');
      const [holder, share] = await shareDish(check.tableId, check.saleId, check.steak, false);
      forgetLinks();
      await shareDish(check.tableId, share!, check.steak, true);
      for (const saleId of [holder!, share!, check.saleId]) await discard(saleId);
      await reconnect();
      expect(printer.comandas()).toHaveLength(1);
      expect(printer.comandas()[0]).toContain(check.steak);
      expect(printer.comandas()[0]).not.toContain(check.trout);
    });

    it('no imprime la comanda si ya no queda ninguna parte', async () => {
      const check = await openCheck({});
      await attempt('offline');
      const [holder, last] = await splitInTwo(check.tableId);
      forgetLinks();
      await discard(holder!);
      await discard(last!);
      await reconnect();
      expect(printer.comandas()).toHaveLength(0);
      expect(statuses(check.orderId, 'order')).toEqual(['cancelled']);
    });

    it('cancela un plato sin dividir aunque otras cuentas compartan el mismo producto', async () => {
      const earlier = await openCheck({});
      const shares = await splitInTwo(earlier.tableId);
      forgetLinks();
      const check = await openCheck({});
      const later = await openCheck({});
      shares.push(...(await splitInTwo(later.tableId)));
      const steak = db.select().from(products).where(eq(products.name, check.steak)).get()!;
      db.update(saleItems)
        .set({ productId: steak.id })
        .where(inArray(saleItems.saleId, shares))
        .run();
      await attempt('offline');

      await discard(check.saleId);

      expect(statuses(check.orderId, 'order')).toEqual(['cancelled']);
      expect(statuses(check.orderId, 'void')).toEqual([]);
    });
  });
});

describe('aviso de anulación', () => {
  it('sale cuando la comanda ya se imprimió', async () => {
    const check = await openCheck({});
    await attempt('ok');
    voidSale(check.saleId);
    await drain();
    expect(printer.voidTickets()).toHaveLength(1);
    expect(statuses(check.orderId, 'order')).toEqual(['printed']);
  });

  it('sale cuando solo una de las copias se imprimió, y la otra ya no sale', async () => {
    const check = await openCheck({ copies: 2 });
    printer.mode = 'ok';
    await createHardwareWorker({ db }).tickOnce(tenantId);
    voidSale(check.saleId);
    await drain();
    expect(printer.comandas()).toHaveLength(1);
    expect(printer.voidTickets()).toHaveLength(2);
    expect(statuses(check.orderId, 'order').sort()).toEqual(['cancelled', 'printed']);
  });

  it('sale cuando un intento dudoso quedó tapado por una impresora apagada', async () => {
    const check = await openCheck({});
    await attempt('doubt');
    advance(MINUTE_MS + 1000);
    await attempt('offline');
    voidSale(check.saleId);
    await drain();
    printer.mode = 'ok';
    await reconnect();
    expect(printer.comandas()).toHaveLength(1);
    expect(printer.voidTickets()).toHaveLength(1);
    expect(jobs(check.orderId, 'order')[0]).toMatchObject({
      status: 'cancelled',
      lastError: { errorCode: 'DEVICE_OFFLINE' },
    });
  });

  it('sale cuando el administrador reintentó una comanda dudosa', async () => {
    const check = await openCheck({});
    await attempt('doubt');
    await as('admin').peripherals.retryHardwareOutbox({ id: jobs(check.orderId, 'order')[0]!.id });
    await attempt('offline');
    voidSale(check.saleId);
    expect(statuses(check.orderId, 'void')).toEqual(['queued']);
  });

  it('sale cuando la aplicación se cerró a mitad de la impresión', async () => {
    const check = await openCheck({});
    patchComandas(check.orderId, {
      status: 'submitting',
      claimToken: 'cerrada',
      lockedAt: new Date(Date.now() - 24 * 60 * MINUTE_MS).toISOString(),
    });
    const worker = createHardwareWorker({ db });
    worker.start();
    try {
      await vi.waitFor(() => expect(statuses(check.orderId, 'order')).toEqual(['queued']));
    } finally {
      await worker.stop();
    }
    voidSale(check.saleId);
    await attempt('ok');
    expect(printer.voidTickets()).toHaveLength(1);
    expect(printer.comandas()).toHaveLength(0);
  });

  it('sale para una comanda anterior a la marca de papel, pero el plato anulado no', async () => {
    const check = await openCheck({});
    patchComandas(check.orderId, { payloadVersion: 1 });
    await attempt('offline');
    voidSale(check.saleId);
    await reconnect();
    expect(printer.voidTickets()).toHaveLength(1);
    expect(printer.comandas()).toHaveLength(0);
  });

  it('sale si la impresora se configuró después de enviar el pedido', async () => {
    const check = await openCheck({ mode: 'none' });
    expect(jobs(check.orderId, 'order')).toHaveLength(0);
    db.update(kdsStations)
      .set({ printerConfig: { mode: 'tcp', host: '192.168.1.55', port: 9100 } })
      .where(eq(kdsStations.id, check.stationId))
      .run();
    voidSale(check.saleId);
    expect(statuses(check.orderId, 'void')).toEqual(['queued']);
  });
});

describe('reintento manual de una comanda detenida', () => {
  it('imprime solo los platos vigentes tras una anulación parcial', async () => {
    const check = await openCheck({});
    await attempt('offline');
    patchComandas(check.orderId, { status: 'dead_letter', nextRetryAt: null });
    await voidDish(check.saleId, check.trout);
    expect(statuses(check.orderId, 'order')).toEqual(['dead_letter']);
    await as('admin').peripherals.retryHardwareOutbox({ id: jobs(check.orderId, 'order')[0]!.id });
    await attempt('ok');
    expect(printer.papers).toHaveLength(1);
    expect(printer.comandas()[0]).toContain(check.steak);
    expect(printer.comandas()[0]).not.toContain(check.trout);
  });

  it('no hace nada si se anuló toda la comanda', async () => {
    const check = await openCheck({});
    await attempt('offline');
    patchComandas(check.orderId, { status: 'dead_letter', nextRetryAt: null });
    voidSale(check.saleId);
    await as('admin').peripherals.retryHardwareOutbox({ id: jobs(check.orderId, 'order')[0]!.id });
    await attempt('ok');
    expect(statuses(check.orderId, 'order')).toEqual(['cancelled']);
    expect(printer.papers).toHaveLength(0);
  });
});

describe('reintento manual que coincide con el proceso de impresión', () => {
  it('no devuelve a la cola una comanda que ya se está imprimiendo', async () => {
    const check = await openCheck({});
    await attempt('offline');
    advance(2 * MINUTE_MS);
    printer.mode = 'ok';
    const [job] = jobs(check.orderId, 'order');

    await Promise.all([
      as('admin').peripherals.retryHardwareOutbox({ id: job!.id }),
      createHardwareWorker({ db }).tickOnce(tenantId),
    ]);

    expect(printer.comandas()).toHaveLength(1);
    expect(statuses(check.orderId, 'order')).toEqual(['printed']);
    voidSale(check.saleId);
    await drain();
    expect(printer.voidTickets()).toHaveLength(1);
  });
});

describe('comprobación antes de imprimir', () => {
  it.each<StationMode>(['tcp', 'site_printer'])(
    'rehace la comanda con el papel y los caracteres de la estación %s',
    async mode => {
      const check = await openCheck({
        mode,
        paperWidth: '58mm',
        characterSet: 'cp437',
        note: 'Término medio, sin sal y con la salsa aparte',
      });
      const [stored] = jobs(check.orderId, 'order');
      const { document } = payloadOf(stored!);
      advance(11 * MINUTE_MS);
      await attempt('ok');

      const late = [...document.lines];
      late.splice(
        2,
        0,
        { text: 'IMPRESION TARDIA', align: 'center', bold: true },
        { text: 'VERIFIQUE ANTES DE PREPARAR', align: 'center', bold: true }
      );
      expect(printer.papers).toEqual([
        buildEscPosBytes(
          { ...document, lines: late },
          { paperWidth: '58mm', characterSet: 'cp437' }
        ),
      ]);
    }
  );

  it('rehace también una comanda anterior que no guardó el formato del papel', async () => {
    const check = await openCheck({});
    db.run(sql`UPDATE hardware_outbox SET payload = json_remove(payload, '$.ticketFormat')`);
    advance(11 * MINUTE_MS);
    await attempt('ok');
    expect(printer.comandas()).toHaveLength(1);
    expect(printer.comandas()[0]).toContain('IMPRESION TARDIA');
    expect(printer.comandas()[0]).toContain(check.steak);
  });

  it('imprime los bytes guardados si no puede armar el aviso de tardanza', async () => {
    const check = await openCheck({});
    const stored = payloadOf(jobs(check.orderId, 'order')[0]!).escposBytes;
    corruptLines(check.orderId);
    advance(11 * MINUTE_MS);
    await attempt('ok');
    expect(printer.papers.map(bytes => Array.from(bytes))).toEqual([stored]);
  });

  it('no imprime un plato anulado si no puede armar la comanda vigente', async () => {
    const check = await openCheck({});
    await voidDish(check.saleId, check.steak);
    corruptLines(check.orderId);
    await attempt('ok');
    expect(printer.papers).toHaveLength(0);
    expect(statuses(check.orderId, 'order')).toEqual(['retrying']);
  });

  it('nunca lee el pedido de otro negocio', async () => {
    const check = await openCheck({});
    const stored = payloadOf(jobs(check.orderId, 'order')[0]!).escposBytes;
    const otherTenant = nanoid();
    db.insert(tenants)
      .values({ id: otherTenant, name: 'Otro negocio', slug: `otro-${otherTenant}` })
      .run();
    // Same ids, foreign owner: the order looks fully voided only to that tenant.
    db.run(sql`PRAGMA foreign_keys = OFF`);
    db.update(kdsOrders)
      .set({ tenantId: otherTenant })
      .where(eq(kdsOrders.id, check.orderId))
      .run();
    db.update(kdsOrderLines)
      .set({ tenantId: otherTenant, status: 'voided' })
      .where(eq(kdsOrderLines.orderId, check.orderId))
      .run();
    db.run(sql`PRAGMA foreign_keys = ON`);
    await attempt('ok');
    expect(printer.papers.map(bytes => Array.from(bytes))).toEqual([stored]);
  });
});
