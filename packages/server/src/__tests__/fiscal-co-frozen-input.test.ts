/**
 * What a Colombian sale freezes into its fiscal document, from checkout to XML.
 * @module __tests__/fiscal-co-frozen-input
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, desc, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  customerLedgerEntries,
  customers,
  fiscalDocuments,
  fiscalEmissionIntents,
  fiscalNumberingResolutions,
  fiscalOutbox,
  identificationTypes,
  inventoryBalances,
  products,
  receiptTemplates,
  regimeTypes,
  salePayments,
  saleReturns,
  sales,
  sites,
  tenantLocaleSettings,
  tenants,
  unitXProduct,
  units,
  users,
} from '../db/schema.js';
import { seedCustomerReferenceCatalogs } from '../services/customers/reference-catalog-defaults.js';
import { enqueueFiscalEmission } from '../services/fiscal/orchestrator.js';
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

describe('vencimiento de una venta a crédito', () => {
  const silentLog = { warn() {}, info() {}, debug() {}, error() {} };
  const splitCredit: Partial<SaleInput> = {
    payments: [
      { method: 'cash', amount: 5_000 },
      { method: 'credit', amount: 15_000 },
    ],
  };
  const customerWithTerm = (defaultCreditTermDays: number | null) =>
    seedCustomer({ creditLimit: 100_000, defaultCreditTermDays });
  const sellOnCredit = async (termDays: number | null) =>
    sell(20_000, { customerId: await customerWithTerm(termDays), ...splitCredit });
  const ledgerDueDate = (saleId: string) =>
    getDatabase()
      .select({ dueDate: customerLedgerEntries.dueDate })
      .from(customerLedgerEntries)
      .where(
        and(
          eq(customerLedgerEntries.referenceSaleId, saleId),
          eq(customerLedgerEntries.kind, 'sale')
        )
      )
      .get()!.dueDate;
  const dueDates = (xml: string | null) =>
    [...xml!.matchAll(/<cbc:PaymentDueDate>([^<]+)</g)].map(match => match[1]);
  const saleXml = async (saleId: string) => (await waitForDocument(saleId, 'DEE')).xmlRef!;
  const voidXml = async (saleId: string) => {
    await api().sales.void({ id: saleId, reason: 'Prueba' });
    return (await waitForDocument(saleId, 'NC')).xmlRef!;
  };
  const returnXml = async (saleId: string) => {
    await api().sales.returnSale({ id: saleId });
    const { id } = getDatabase()
      .select({ id: saleReturns.id })
      .from(saleReturns)
      .where(eq(saleReturns.saleId, saleId))
      .get()!;
    return (await waitForDocument(id, 'NC')).xmlRef!;
  };
  /** Emits a sale through the path without an intent; the sale closes while DIAN is off. */
  const enqueueDirectly = async (saleId: string) => {
    await setTenantSettings({ fiscal_dian_enabled: true });
    await enqueueFiscalEmission({
      db: getDatabase(),
      tenantId,
      userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
      log: silentLog,
    });
    await server.fiscalWorker.tickOnce(tenantId);
    return saleXml(saleId);
  };
  const sellWithoutIntent = async (termDays: number) => {
    await setTenantSettings({ fiscal_dian_enabled: false });
    return sellOnCredit(termDays);
  };
  const receiptDueDates = async (saleId: string) =>
    (await api().sales.getById({ id: saleId })).fiscalDocuments.map(document => [
      document.source,
      document.creditDueDate,
    ]);
  const outboxOf = (documentId: string) =>
    getDatabase()
      .select()
      .from(fiscalOutbox)
      .where(eq(fiscalOutbox.fiscalDocumentId, documentId))
      .orderBy(desc(fiscalOutbox.createdAt))
      .get()!;
  const patchFrozenInput = (documentId: string, patch: Record<string, unknown>) => {
    const { id, payload } = outboxOf(documentId);
    const adapterInput = { ...(payload.adapterInput as object), ...patch };
    getDatabase()
      .update(fiscalOutbox)
      .set({ payload: { ...payload, adapterInput } })
      .where(eq(fiscalOutbox.id, id))
      .run();
  };

  it.each([
    ['una venta nueva', async () => (await sellOnCredit(30)).id, saleXml],
    [
      'un borrador completado',
      async () => {
        const draft = await sell(20_000, {
          customerId: await customerWithTerm(30),
          status: 'draft',
          paymentStatus: 'pending',
        });
        await api().sales.completeDraft({
          saleId: draft.id,
          paymentMethod: 'cash',
          ...splitCredit,
        });
        return draft.id;
      },
      saleXml,
    ],
    ['una nota de anulación', async () => (await sellOnCredit(30)).id, voidXml],
    ['una nota de devolución', async () => (await sellOnCredit(30)).id, returnXml],
    [
      'una venta encolada sin intención',
      async () => (await sellWithoutIntent(30)).id,
      enqueueDirectly,
    ],
  ])('declara el vencimiento de la cartera en %s', async (_label, createSale, emit) => {
    const saleId = await createSale();
    const xml = await emit(saleId);
    const dueDate = ledgerDueDate(saleId)!;
    expect(dueDate > issueDateOf(xml)).toBe(true);
    // The cash group carries no due date, so the credit one is the only match.
    expect(xml).toContain(paymentGroup('2', 'ZZZ', dueDate) + paymentGroup('1', '10'));
    expect(dueDates(xml)).toEqual([dueDate]);
  });

  it('toma el crédito del encabezado de la venta si no tiene filas de pago', async () => {
    const sale = await sellWithoutIntent(30);
    const db = getDatabase();
    db.delete(salePayments).where(eq(salePayments.saleId, sale.id)).run();
    db.update(sales).set({ paymentMethod: 'credit' }).where(eq(sales.id, sale.id)).run();
    expect(dueDates(await enqueueDirectly(sale.id))).toEqual([ledgerDueDate(sale.id)]);
  });

  it('conserva la fecha acordada aunque cambie el plazo del cliente', async () => {
    const customerId = await customerWithTerm(30);
    const sale = await sell(20_000, { customerId, ...splitCredit });
    const agreed = ledgerDueDate(sale.id);
    getDatabase()
      .update(customers)
      .set({ defaultCreditTermDays: 90 })
      .where(eq(customers.id, customerId))
      .run();

    const frozenInIntent = (kind: 'DEE' | 'NC') =>
      (
        getDatabase()
          .select({ payload: fiscalEmissionIntents.payload })
          .from(fiscalEmissionIntents)
          .where(
            and(eq(fiscalEmissionIntents.sourceId, sale.id), eq(fiscalEmissionIntents.kind, kind))
          )
          .get()!.payload.adapterInput as Record<string, unknown>
      ).creditDueDate;
    expect(frozenInIntent('DEE')).toBe(agreed);
    expect(dueDates(await saleXml(sale.id))).toEqual([agreed]);
    expect(dueDates(await voidXml(sale.id))).toEqual([agreed]);
    // The note takes it from its original once numbered, never from its own intent.
    expect(frozenInIntent('NC')).toBeUndefined();
    // Only the sale document prints it; the note does not set a date to pay.
    expect(await receiptDueDates(sale.id)).toEqual([
      ['sale', agreed],
      ['void', null],
    ]);
  });

  it('vence el día de la venta con un plazo de cero días', async () => {
    const sale = await sellOnCredit(0);
    const xml = await saleXml(sale.id);
    expect(dueDates(xml)).toEqual([issueDateOf(xml)]);
    expect(await receiptDueDates(sale.id)).toEqual([['sale', issueDateOf(xml)]]);
  });

  it('nunca vence antes de un documento emitido después del plazo', async () => {
    const sale = await sellWithoutIntent(0);
    getDatabase()
      .update(customerLedgerEntries)
      .set({ dueDate: '2026-01-31' })
      .where(eq(customerLedgerEntries.referenceSaleId, sale.id))
      .run();
    const xml = await enqueueDirectly(sale.id);
    expect(dueDates(xml)).toEqual([issueDateOf(xml)]);
    expect(await receiptDueDates(sale.id)).toEqual([['sale', issueDateOf(xml)]]);
    // The note repeats the date its original declared, not the one agreed.
    expect(dueDates(await voidXml(sale.id))).toEqual([issueDateOf(xml)]);
  });

  it('no imprime vencimiento si el cliente no tiene plazo', async () => {
    const sale = await sellOnCredit(null);
    const xml = await saleXml(sale.id);
    expect(dueDates(xml)).toEqual([issueDateOf(xml)]);
    expect(await receiptDueDates(sale.id)).toEqual([['sale', null]]);
  });

  it('repite en la nota la fecha de emisión que declaró un documento anterior', async () => {
    const sale = await sellOnCredit(30);
    const original = await waitForDocument(sale.id, 'DEE');
    patchFrozenInput(original.id, { creditDueDate: undefined, issueDate: '2026-01-31' });
    expect(dueDates(await voidXml(sale.id))).toEqual(['2026-01-31']);
  });

  it.each([
    ['creado de último', 60_000, 'none'],
    ['creado de último, aunque un reloj corregido le ponga una fecha anterior', -60_000, 'none'],
    ['firmado, aunque un reloj atrasado lo haya creado primero', -60_000, 'latest'],
    // Lifting an outage could send an older attempt, which then took the signed CUFE too.
    ['creado de último cuando ambos llevan el CUFE firmado', -60_000, 'both'],
  ] as const)('usa el intento %s', async (_label, offsetMs, signed) => {
    const sale = await sellOnCredit(30);
    const original = await waitForDocument(sale.id, 'DEE');
    const first = outboxOf(original.id);
    const db = getDatabase();
    db.update(fiscalOutbox)
      .set({
        cufe: { none: null, latest: 'rejected-cufe', both: original.cufe }[signed],
      })
      .where(eq(fiscalOutbox.id, first.id))
      .run();
    db.insert(fiscalOutbox)
      .values({
        ...first,
        id: nanoid(),
        cufe: signed === 'none' ? null : original.cufe,
        payload: {
          ...first.payload,
          adapterInput: {
            ...(first.payload.adapterInput as object),
            creditDueDate: '2027-03-15',
            issueDate: '2027-02-13',
          },
        },
        createdAt: new Date(Date.parse(first.createdAt) + offsetMs).toISOString(),
      })
      .run();

    expect(await receiptDueDates(sale.id)).toEqual([['sale', '2027-03-15']]);
    const note = await voidXml(sale.id);
    expect(dueDates(note)).toEqual(['2027-03-15']);
    expect(note).toMatch(
      /<cac:BillingReference>.*<cbc:IssueDate>2027-02-13<.*<\/cac:BillingReference>/
    );
  });

  it.each(['cfdi-mx', 'sii-cl'])(
    'no imprime vencimiento en un documento de %s',
    async providerId => {
      const sale = await sellOnCredit(30);
      const { id } = await waitForDocument(sale.id, 'DEE');
      getDatabase()
        .update(fiscalDocuments)
        .set({ providerId })
        .where(eq(fiscalDocuments.id, id))
        .run();
      expect(await receiptDueDates(sale.id)).toEqual([['sale', null]]);
    }
  );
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

    await api().sales.void({ id: sale.id, reason: 'Propina' });
    await server.fiscalWorker.tickOnce(tenantId);
    const documents = db.select().from(fiscalDocuments).all();
    expect(documents.filter(document => document.sourceId === sale.id)).toEqual([]);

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

describe('person type and regime of the buyer', () => {
  /** What DIAN reads of the buyer: person type, id type and regime. */
  const declared = (xml: string) => {
    const party = /<cac:AccountingCustomerParty>.*<\/cac:AccountingCustomerParty>/.exec(xml)![0];
    return {
      person: /<cbc:AdditionalAccountID>(\d)</.exec(party)![1],
      idType: /schemeName="(\d+)"/.exec(party)![1],
      regime: /<cbc:TaxLevelCode listName="(\d+)"/.exec(party)![1],
    };
  };
  const invoiceFor = (customerId: string) =>
    sell(10_000, { customerId, electronicInvoice: { buyer: INVOICE_BUYER } });

  beforeAll(() => {
    seedCustomerReferenceCatalogs(getDatabase(), {
      tenantId,
      countryCode: 'CO',
      now: new Date().toISOString(),
    });
  });

  it('declares what the customer record says, also on a later note', async () => {
    // A natural person with a NIT: the id type alone would read as a company.
    const customerId = await seedCustomer({
      taxId: '900373115-3',
      identificationTypeId: 'NIT',
      personTypeId: 'natural',
      regimeTypeId: '49',
    });
    const sale = await sell(10_000, { customerId });
    const expected = { person: '2', idType: '31', regime: '49' };
    expect(declared((await waitForDocument(sale.id, 'DEE')).xmlRef!)).toEqual(expected);
    const invoice = await invoiceFor(customerId);
    expect(declared((await waitForDocument(invoice.id, 'FEV')).xmlRef!)).toEqual(expected);

    getDatabase()
      .update(customers)
      .set({ personTypeId: 'juridica', regimeTypeId: '48' })
      .where(eq(customers.id, customerId))
      .run();
    await api().sales.void({ id: sale.id, reason: 'Prueba' });
    expect(declared((await waitForDocument(sale.id, 'NC')).xmlRef!)).toEqual(expected);
  });

  it('reads a stored catalog id, and ignores the catalog of another tenant', async () => {
    const db = getDatabase();
    const ownId = (table: typeof identificationTypes | typeof regimeTypes, code: string) =>
      db
        .select({ id: table.id })
        .from(table)
        .where(and(eq(table.tenantId, tenantId), eq(table.code, code)))
        .get()!.id;
    const otherTenant = nanoid();
    const foreignRegime = nanoid();
    db.insert(tenants).values({ id: otherTenant, name: 'Otra', slug: otherTenant }).run();
    db.insert(regimeTypes)
      .values({ id: foreignRegime, tenantId: otherTenant, code: '48', name: 'Responsable' })
      .run();
    const buyer = { taxId: '1020304050', identificationTypeId: ownId(identificationTypes, 'CC') };

    const own = await sell(10_000, {
      customerId: await seedCustomer({ ...buyer, regimeTypeId: ownId(regimeTypes, '48') }),
    });
    expect(declared((await waitForDocument(own.id, 'DEE')).xmlRef!).regime).toBe('48');
    const foreign = await sell(10_000, {
      customerId: await seedCustomer({ ...buyer, regimeTypeId: foreignRegime }),
    });
    expect(declared((await waitForDocument(foreign.id, 'DEE')).xmlRef!).regime).toBe('49');
  });

  it.each([
    ['TE', '21'],
    ['TDE', '42'],
    ['PEP', '47'],
  ])('declares the foreign id type %s as %s', async (code, idType) => {
    const customerId = await seedCustomer({ taxId: '987654321', identificationTypeId: code });
    const sale = await sell(10_000, { customerId });
    expect(declared((await waitForDocument(sale.id, 'DEE')).xmlRef!).idType).toBe(idType);
  });

  it('falls back to the id type when the record does not say', async () => {
    const customerId = await seedCustomer({ taxId: '900373115-3' });
    const invoice = await invoiceFor(customerId);
    expect(declared((await waitForDocument(invoice.id, 'FEV')).xmlRef!)).toEqual({
      person: '1',
      idType: '31',
      regime: '48',
    });
  });
});

describe('a sale that left under a contingency number', () => {
  it('shows the number that went out everywhere, and keeps the first one for audit', async () => {
    const layout = {
      paperWidth: '80mm' as const,
      blocks: [{ type: 'text' as const, value: '{{sale.saleNumber}}' }],
    };
    getDatabase()
      .insert(receiptTemplates)
      .values({
        id: nanoid(),
        tenantId,
        kind: 'fiscal_dee',
        name: 'Fiscal',
        paperWidth: layout.paperWidth,
        layout,
        isDefault: true,
        isActive: true,
        createdBy: userId,
      })
      .run();
    const sale = await sell(10_000, { electronicInvoice: { buyer: INVOICE_BUYER } });
    const before = await waitForDocument(sale.id, 'FEV');
    await server.fiscalWorker.stop();
    getDatabase()
      .update(fiscalDocuments)
      .set({
        documentNumber: 'CONT7',
        consecutive: 7,
        providerResponse: { contingencyType: '03', contingencyResolutionNumber: '18760009999' },
      })
      .where(eq(fiscalDocuments.id, before.id))
      .run();
    server.fiscalWorker.start();

    const shown = {
      documentNumber: 'CONT7',
      ordinaryDocumentNumber: before.documentNumber,
    };
    const detail = (await api().sales.getById({ id: sale.id })).fiscalDocuments;
    expect(detail).toMatchObject([{ ...shown, resolution: '18760009999', contingencyType: '03' }]);
    const listed = (await api().reports.fiscal.list({ kind: 'FEV' })).items;
    expect(listed.find(item => item.id === before.id)).toMatchObject({
      ...shown,
      resolutionNumber: '18760009999',
    });
    const { header } = await api().reports.fiscal.getByCufe({ cufe: before.cufe });
    expect(header).toMatchObject({ ...shown, resolutionNumber: '18760009999' });

    const reprint = await api().peripherals.renderReceiptShare({ saleId: sale.id, siteId });
    for (const printed of [reprint.html, reprint.text]) {
      expect(printed).toContain('CONT7');
      expect(printed).toContain('18760009999');
      expect(printed).not.toContain(before.documentNumber);
    }
  });

  it('reports no earlier number for a document that kept its own', async () => {
    const sale = await sell(10_000);
    await waitForDocument(sale.id, 'DEE');
    const [document] = (await api().sales.getById({ id: sale.id })).fiscalDocuments;
    expect(document).toMatchObject({ ordinaryDocumentNumber: null, contingencyType: null });
    expect(document!.resolution).toContain('POS');
  });
});
