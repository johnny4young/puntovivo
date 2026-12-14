/**
 * What a Colombian sale freezes into its fiscal document, from checkout to XML.
 * @module __tests__/fiscal-co-frozen-input
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  customers,
  fiscalDocuments,
  fiscalEmissionIntents,
  fiscalNumberingResolutions,
  fiscalOutbox,
  inventoryBalances,
  products,
  sites,
  tenantLocaleSettings,
  tenants,
  unitXProduct,
  units,
  users,
} from '../db/schema.js';
import { registerDevice } from '../services/devices/devicesService.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';
import { appRouter } from '../trpc/router.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;
let siteId: string;
let baseUnitId: string;
// Each critical command needs its own envelope, so every call gets a fresh api().
let api: () => ReturnType<typeof appRouter.createCaller>;

async function setTenantSettings(patch: Record<string, unknown>): Promise<void> {
  const db = getDatabase();
  const row = await db.select().from(tenants).where(eq(tenants.id, tenantId)).get();
  await db
    .update(tenants)
    .set({ settings: { ...((row?.settings as Record<string, unknown>) ?? {}), ...patch } })
    .where(eq(tenants.id, tenantId))
    .run();
}

async function insertResolution(kind: 'DEE' | 'FEV' | 'NC', prefix: string): Promise<string> {
  const id = nanoid();
  const now = new Date().toISOString();
  await getDatabase()
    .insert(fiscalNumberingResolutions)
    .values({
      id,
      tenantId,
      siteId,
      kind,
      resolutionNumber: '18760000001',
      prefix,
      fromNumber: 1,
      toNumber: 1_000_000,
      currentNumber: 0,
      technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
      validFrom: new Date(Date.now() - 60_000).toISOString(),
      validUntil: new Date(Date.now() + 365 * 24 * 60 * 60 * 1_000).toISOString(),
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
  return id;
}

async function seedProduct(price: number): Promise<string> {
  const db = getDatabase();
  const productId = nanoid();
  const now = new Date().toISOString();
  await db.insert(products).values({
    id: productId,
    tenantId,
    name: `Taladro ${productId.slice(0, 4)}`,
    sku: `EI-${nanoid(6)}`,
    price,
    price2: price,
    price3: price,
    cost: price / 2,
    marginPercent1: 0,
    marginPercent2: 0,
    marginPercent3: 0,
    marginAmount1: 0,
    marginAmount2: 0,
    marginAmount3: 0,
    taxRate: 0,
    initialCost: price / 2,
    minStock: 0,
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });
  await db.insert(unitXProduct).values({
    id: nanoid(),
    productId,
    unitId: baseUnitId,
    equivalence: 1,
    price,
    isBase: true,
    createdAt: now,
    updatedAt: now,
  });
  await db.insert(inventoryBalances).values({
    id: nanoid(),
    tenantId,
    siteId,
    productId,
    onHand: 50,
    reserved: 0,
    createdAt: now,
    updatedAt: now,
  });
  return productId;
}

const INVOICE_BUYER = {
  name: 'Ferretería La 14 SAS',
  identificationTypeCode: '31',
  identificationNumber: '900.373.115',
};

type SaleInput = Parameters<ReturnType<typeof appRouter.createCaller>['sales']['create']>[0];

async function sell(price: number, overrides: Partial<SaleInput> = {}) {
  const productId = await seedProduct(price);
  return api().sales.create({
    items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: price, discount: 0 }],
    paymentMethod: 'cash',
    paymentStatus: 'paid',
    status: 'completed',
    discountAmount: 0,
    ...overrides,
  });
}

async function seedCustomer(values: Partial<typeof customers.$inferInsert> = {}): Promise<string> {
  const id = nanoid();
  await getDatabase()
    .insert(customers)
    .values({ id, tenantId, name: 'Cliente Prueba', taxId: '1020304050', ...values });
  return id;
}

async function waitForDocument(sourceId: string, kind: 'DEE' | 'FEV' | 'NC') {
  const deadline = Date.now() + 2_000;
  while (Date.now() < deadline) {
    const doc = await getDatabase()
      .select()
      .from(fiscalDocuments)
      .where(
        and(
          eq(fiscalDocuments.tenantId, tenantId),
          eq(fiscalDocuments.sourceId, sourceId),
          eq(fiscalDocuments.kind, kind)
        )
      )
      .get();
    if (doc) return doc;
    await new Promise(resolve => setTimeout(resolve, 10));
  }
  throw new Error(`No ${kind} document for ${sourceId}`);
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
  const db = getDatabase();
  const admin = await db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
  if (!admin) throw new Error('Expected seeded admin user');
  tenantId = admin.tenantId;
  userId = admin.id;
  const site = await db
    .select()
    .from(sites)
    .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
    .get();
  if (!site) throw new Error('Expected seeded site');
  siteId = site.id;
  const unit = await db
    .select()
    .from(units)
    .where(and(eq(units.tenantId, tenantId), eq(units.abbreviation, 'UND')))
    .get();
  if (!unit) throw new Error('Expected seeded UND unit');
  baseUnitId = unit.id;

  await setTenantSettings({
    fiscal_dian_enabled: true,
    fiscal: { co: { nit: '900373115-3', softwareId: 'sw-test', softwarePin: '12301' } },
  });
  const now = new Date().toISOString();
  await db
    .insert(tenantLocaleSettings)
    .values({
      tenantId,
      countryCode: 'CO',
      localeOverride: null,
      currencyOverride: null,
      timezoneOverride: null,
      firstDayOfWeekOverride: null,
      updatedAt: now,
    })
    .onConflictDoUpdate({
      target: tenantLocaleSettings.tenantId,
      set: { countryCode: 'CO', updatedAt: now },
    });
  await insertResolution('DEE', 'POS');
  await insertResolution('NC', 'NC');
  await insertResolution('FEV', 'FE');

  const device = await registerDevice(db, {
    tenantId,
    userId,
    kind: 'web',
    name: 'fiscal-co-frozen-input.test',
  });
  const fresh = makeFreshContextFactory({
    db,
    serverApp: server.app,
    tenantId,
    userId,
    email: 'admin@localhost',
    siteId,
    deviceId: device.deviceId,
    defaultRole: 'admin',
  });
  api = () => appRouter.createCaller(fresh());
  await api().cashSessions.open({
    registerName: `frozen-${nanoid(4)}`,
    openingFloat: 100,
    denominations: [{ value: 100, count: 1 }],
  });
});

afterAll(async () => {
  await server.close();
});

/** One PaymentMeans group as the XML writes it. */
function paymentGroup(formId: '1' | '2', code: string, dueDate?: string): string {
  const due = dueDate ? `<cbc:PaymentDueDate>${dueDate}</cbc:PaymentDueDate>` : '';
  return `<cac:PaymentMeans><cbc:ID>${formId}</cbc:ID><cbc:PaymentMeansCode>${code}</cbc:PaymentMeansCode>${due}</cac:PaymentMeans>`;
}
const issueDateOf = (xml: string) => /<cbc:IssueDate>([^<]+)</.exec(xml)![1]!;

describe('payment means of a Colombian sale', () => {
  it('declares the credit part of a split payment, on the sale and on its void', async () => {
    const customerId = await seedCustomer({ creditLimit: 100_000 });
    const sale = await sell(20_000, {
      customerId,
      payments: [
        { method: 'cash', amount: 5_000 },
        { method: 'credit', amount: 15_000 },
      ],
    });
    const xml = (await waitForDocument(sale.id, 'DEE')).xmlRef!;
    const groups = paymentGroup('2', 'ZZZ', issueDateOf(xml)) + paymentGroup('1', '10');
    expect(xml).toContain(groups);

    await api().sales.void({ id: sale.id, reason: 'Prueba' });
    expect((await waitForDocument(sale.id, 'NC')).xmlRef).toContain(groups);
  });

  it('declares one group per tender when nothing is on credit', async () => {
    const sale = await sell(20_000, {
      payments: [
        { method: 'cash', amount: 5_000 },
        { method: 'card', amount: 8_000 },
        { method: 'card', amount: 7_000 },
      ],
    });
    const xml = (await waitForDocument(sale.id, 'DEE')).xmlRef!;
    expect(xml.match(/<cac:PaymentMeans>.*<\/cac:PaymentMeans>/)![0]).toBe(
      paymentGroup('1', '10') + paymentGroup('1', '48')
    );
  });
});

describe('a tip larger than the sale', () => {
  it('is refused before numbering, also when the intent is queued again', async () => {
    const db = getDatabase();
    const numbers = () =>
      db
        .select({ current: fiscalNumberingResolutions.currentNumber })
        .from(fiscalNumberingResolutions)
        .where(eq(fiscalNumberingResolutions.kind, 'DEE'))
        .get()!.current;
    const before = numbers();
    const sale = await sell(10_000, { tipAmount: 10_001 });
    const intent = () =>
      db
        .select()
        .from(fiscalEmissionIntents)
        .where(eq(fiscalEmissionIntents.sourceId, sale.id))
        .get()!;
    const refused = { status: 'blocked', lastError: { reason: 'charge_exceeds_total' } };
    expect(intent()).toMatchObject(refused);

    await api().reports.fiscal.retryIntent({ intentId: intent().id });
    await server.fiscalWorker.tickOnce(tenantId);
    expect(intent()).toMatchObject(refused);
    expect(numbers()).toBe(before);

    const allowed = await sell(10_000, { tipAmount: 10_000 });
    expect((await waitForDocument(allowed.id, 'DEE')).xmlRef).toContain(
      '<cbc:BaseAmount currencyID="COP">10000.00</cbc:BaseAmount>'
    );
  });
});

describe('billing reference of a note', () => {
  const sellOn = async (kind: 'DEE' | 'FEV', originalDate: string) => {
    const sale = await sell(
      10_000,
      kind === 'FEV' ? { electronicInvoice: { buyer: INVOICE_BUYER } } : {}
    );
    const original = await waitForDocument(sale.id, kind);
    const db = getDatabase();
    const ofOriginal = eq(fiscalOutbox.fiscalDocumentId, original.id);
    const { payload } = db.select().from(fiscalOutbox).where(ofOriginal).get()!;
    const adapterInput = { ...(payload.adapterInput as object), issueDate: originalDate };
    db.update(fiscalOutbox)
      .set({ payload: { ...payload, adapterInput } })
      .where(ofOriginal)
      .run();
    return { sale, original };
  };
  const reference = (
    original: { documentNumber: string; cufe: string },
    scheme: string,
    tail: string
  ) =>
    `<cac:BillingReference><cac:InvoiceDocumentReference><cbc:ID>${original.documentNumber}</cbc:ID>` +
    `<cbc:UUID schemeName="${scheme}">${original.cufe}</cbc:UUID>${tail}</cac:InvoiceDocumentReference></cac:BillingReference>`;

  it('names the date and type of the POS document it corrects', async () => {
    const { sale, original } = await sellOn('DEE', '2026-01-31');
    await api().sales.void({ id: sale.id, reason: 'Prueba' });
    expect((await waitForDocument(sale.id, 'NC')).xmlRef).toContain(
      reference(
        original,
        'CUDE-SHA384',
        '<cbc:IssueDate>2026-01-31</cbc:IssueDate><cbc:DocumentTypeCode>20</cbc:DocumentTypeCode>'
      )
    );
  });

  it.each([
    ['ordinary', null, 'CUFE-SHA384'],
    ['type 03', { contingencyType: '03' }, 'CUDE-SHA384'],
  ])('names only the date of an %s invoice', async (_label, providerResponse, scheme) => {
    const { sale, original } = await sellOn('FEV', '2026-01-31');
    getDatabase()
      .update(fiscalDocuments)
      .set({ providerResponse })
      .where(eq(fiscalDocuments.id, original.id))
      .run();
    await api().sales.void({ id: sale.id, reason: 'Prueba' });
    expect((await waitForDocument(sale.id, 'NC')).xmlRef).toContain(
      reference(original, scheme, '<cbc:IssueDate>2026-01-31</cbc:IssueDate>')
    );
  });
});
