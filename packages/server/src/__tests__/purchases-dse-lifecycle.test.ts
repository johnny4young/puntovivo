import { and, eq } from 'drizzle-orm';
import { afterEach, describe, expect, it } from 'vitest';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  fiscalDocuments,
  fiscalEmissionIntents,
  fiscalNumberingResolutions,
  fiscalOutbox,
  providerPayableInvoices,
  sites,
  tenantLocaleSettings,
  tenants,
  users,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { registerDevice } from '../services/devices/devicesService.js';
import { materializeNextFiscalEmissionIntent } from '../services/fiscal/orchestrator.js';
import { computeMorningRecap } from '../services/operations/morning.js';
import {
  computeComprehensiveDayCloseReport,
  fiscalDocumentsInWindow,
} from '../services/reports/comprehensive-day-close.js';
import { signDayClose } from '../services/reports/day-close-signoff.js';
import { makeEnvelopeHeadersProxy } from './utils/criticalCommandFixture.js';

describe('Ciclo de vida DSE / NADS en compras, aislamiento y reportes', () => {
  let server: PuntovivoServer | null = null;

  afterEach(async () => {
    if (server) {
      await server.close();
      server = null;
    }
  });

  async function setupCoTenantWithDseRange(srv: PuntovivoServer) {
    const db = getDatabase();
    const tenant = db.select().from(tenants).limit(1).get()!;
    const user = db.select().from(users).limit(1).get()!;
    const site = db.select().from(sites).limit(1).get()!;
    const device = await registerDevice(db, {
      tenantId: tenant.id,
      userId: user.id,
      kind: 'web',
      name: 'DSE Test Register',
    });
    const ctx: Context = {
      req: {
        server: srv.app,
        headers: makeEnvelopeHeadersProxy({
          getDeviceId: () => device.deviceId,
          getSiteId: () => site.id,
        }),
        user: { userId: user.id, email: user.email, role: 'admin', tenantId: tenant.id },
        jwtVerify: async () => {},
      } as unknown as Context['req'],
      res: {} as unknown as Context['res'],
      db,
      user: { id: user.id, email: user.email, role: 'admin', tenantId: tenant.id },
      tenantId: tenant.id,
      siteId: site.id,
    };
    const caller = appRouter.createCaller(ctx);

    const nextSettings = {
      ...((tenant.settings ?? {}) as Record<string, unknown>),
      fiscal_dian_enabled: true,
      fiscal: {
        co: {
          enabled: true,
          environment: 'habilitacion',
          nit: '900373115',
          softwareId: 'sw-test-01',
          softwarePin: '12345',
        },
      },
    };
    db.update(tenants).set({ settings: nextSettings }).where(eq(tenants.id, tenant.id)).run();
    db.insert(tenantLocaleSettings)
      .values({
        tenantId: tenant.id,
        countryCode: 'CO',
      })
      .onConflictDoUpdate({
        target: tenantLocaleSettings.tenantId,
        set: {
          countryCode: 'CO',
        },
      })
      .run();

    const dseRange = await caller.fiscalNumbering.create({
      siteId: site.id,
      kind: 'DSE',
      resolutionNumber: '18764009998877',
      resolutionDate: '2026-01-01',
      prefix: 'DSE',
      fromNumber: 1,
      toNumber: 500,
      validFrom: '2026-01-01',
      validUntil: '2027-12-31',
      technicalKey: 'should-be-dropped',
      environment: 'habilitacion',
    });
    const storedDseRange = db
      .select()
      .from(fiscalNumberingResolutions)
      .where(eq(fiscalNumberingResolutions.id, dseRange.id))
      .get();
    expect(storedDseRange?.technicalKey).toBeNull();

    const country = await caller.countries.create({ name: 'Colombia DSE', code: 'CO' });
    const dept = await caller.departments.create({
      countryId: country!.id,
      name: 'Antioquia',
      code: '05',
    });
    const city = await caller.cities.create({
      departmentId: dept!.id,
      name: 'Medellín',
      code: '05001',
    });

    const provider = await caller.providers.create({
      name: 'Finca El Roble',
      taxId: '800197268-4',
      taxIdTypeCode: '31',
      isElectronicInvoicer: false,
      isNonResident: false,
      personType: 'natural',
      address: 'Vereda El Roble Km 2',
      postalCode: '050001',
      cityId: city!.id,
      countryCode: 'CO',
    });

    const unitsList = await caller.units.list({ page: 1, perPage: 20 });
    const unitId = unitsList.items[0]!.id;
    const product = await caller.products.create({
      name: 'Café en grano',
      sku: 'CAFE-DSE-1',
      price: 25000,
      cost: 15000,
    });

    return {
      db,
      ctx,
      caller,
      tenantId: tenant.id,
      siteId: site.id,
      country,
      dept,
      city,
      provider,
      unitId,
      product,
    };
  }

  it('emite DSE idempotente, bloquea edición tras aceptación, y auto-aprovisiona NADS en devolución parcial', async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const { db, caller, tenantId, siteId, provider, unitId, product } =
      await setupCoTenantWithDseRange(server);

    const purchase = await caller.purchases.create({
      providerId: provider.id,
      items: [{ productId: product.id, unitId, quantity: 4, costPerUnit: 15000 }],
    });

    const firstEmit = await caller.purchases.emitSupportDocument({ purchaseId: purchase.id });
    const secondEmit = await caller.purchases.emitSupportDocument({ purchaseId: purchase.id });
    expect(secondEmit.intentId).toBe(firstEmit.intentId);

    await materializeNextFiscalEmissionIntent({
      db,
      tenantId,
      log: { warn: () => {}, debug: () => {} },
    });

    const status = await caller.purchases.querySupportDocumentStatus({ purchaseId: purchase.id });
    expect(status.dseDocument).toBeTruthy();
    expect(status.dseDocument!.kind).toBe('DSE');
    expect(status.dseDocument!.purchaseId).toBe(purchase.id);

    const realCuds = 'f1'.repeat(48);
    db.update(fiscalDocuments)
      .set({ status: 'accepted', cufe: realCuds })
      .where(eq(fiscalDocuments.id, status.dseDocument!.id))
      .run();

    await expect(
      caller.purchases.setDocument({
        purchaseId: purchase.id,
        documentType: 'invoice',
        documentNumber: 'NEW-1',
      })
    ).rejects.toThrow(/Support Document/i);

    const purchaseDetail = await caller.purchases.getById({ id: purchase.id });
    await caller.purchases.returnPurchase({
      id: purchase.id,
      reason: 'Producto dañado',
      items: [{ purchaseItemId: purchaseDetail.items[0]!.id, quantity: 1 }],
    });

    await materializeNextFiscalEmissionIntent({
      db,
      tenantId,
      log: { warn: () => {}, debug: () => {} },
    });

    const afterReturn = await caller.purchases.querySupportDocumentStatus({
      purchaseId: purchase.id,
    });
    expect(afterReturn.adjustmentNotes).toHaveLength(1);
    expect(afterReturn.adjustmentNotes[0]!.kind).toBe('NADS');
    expect(afterReturn.adjustmentNotes[0]!.originalCufe).toBe(realCuds);

    const nadsRange = db
      .select()
      .from(fiscalNumberingResolutions)
      .where(eq(fiscalNumberingResolutions.kind, 'NADS'))
      .get();
    expect(nadsRange?.prefix).toBe('NA');
    expect(nadsRange?.siteId).toBe(siteId);
  });

  it('cancela intención DSE no materializada al anular, rechaza facturador electrónico / DANE inválido, y bloquea NADS si DSE fue rechazado', async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const { db, caller, tenantId, country, provider, unitId, product } =
      await setupCoTenantWithDseRange(server);

    const purchase = await caller.purchases.create({
      providerId: provider.id,
      items: [{ productId: product.id, unitId, quantity: 2, costPerUnit: 15000 }],
    });
    // Simular intento bloqueado sin rango activo para probar borrado atómico al anular
    db.update(fiscalNumberingResolutions)
      .set({ status: 'retired', isActive: false })
      .where(eq(fiscalNumberingResolutions.kind, 'DSE'))
      .run();
    const emitted = await caller.purchases.emitSupportDocument({ purchaseId: purchase.id });
    expect(emitted.intentStatus).toBe('blocked');

    await caller.purchases.void({ id: purchase.id, reason: 'Cancelada antes de transmitir' });
    const remaining = db
      .select()
      .from(fiscalEmissionIntents)
      .where(eq(fiscalEmissionIntents.id, emitted.intentId!))
      .get();
    expect(remaining).toBeUndefined();

    // Reactivar rango DSE para las siguientes pruebas
    db.update(fiscalNumberingResolutions)
      .set({ status: 'active', isActive: true })
      .where(eq(fiscalNumberingResolutions.kind, 'DSE'))
      .run();

    // Reporte fiscal listIntents incluye compras (bloqueando temporalmente la resolución para listar el intent)
    db.update(fiscalNumberingResolutions)
      .set({ status: 'retired', isActive: false })
      .where(eq(fiscalNumberingResolutions.kind, 'DSE'))
      .run();
    const purchase2 = await caller.purchases.create({
      providerId: provider.id,
      items: [{ productId: product.id, unitId, quantity: 2, costPerUnit: 15000 }],
    });
    const emit2 = await caller.purchases.emitSupportDocument({ purchaseId: purchase2.id });
    const intents = await caller.reports.fiscal.listIntents({});
    expect(intents.items.some(i => i.purchaseId === purchase2.id)).toBe(true);

    // Reactivar rango, re-armar intento y materializar DSE
    db.update(fiscalNumberingResolutions)
      .set({ status: 'active', isActive: true })
      .where(eq(fiscalNumberingResolutions.kind, 'DSE'))
      .run();
    await caller.reports.fiscal.retryIntent({ intentId: emit2.intentId! });
    await materializeNextFiscalEmissionIntent({
      db,
      tenantId,
      log: { warn: () => {}, debug: () => {} },
    });
    const dse2 = db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.purchaseId, purchase2.id))
      .get()!;
    db.update(fiscalDocuments)
      .set({ status: 'rejected', cufe: 'e2'.repeat(48) })
      .where(eq(fiscalDocuments.id, dse2.id))
      .run();
    db.update(fiscalOutbox)
      .set({ status: 'rejected' })
      .where(eq(fiscalOutbox.fiscalDocumentId, dse2.id))
      .run();
    const detail2 = await caller.purchases.getById({ id: purchase2.id });
    await caller.purchases.returnPurchase({
      id: purchase2.id,
      reason: 'Devolución tras rechazo DSE',
      items: [{ purchaseItemId: detail2.items[0]!.id, quantity: 1 }],
    });
    await materializeNextFiscalEmissionIntent({
      db,
      tenantId,
      log: { warn: () => {}, debug: () => {} },
    });
    const status2 = await caller.purchases.querySupportDocumentStatus({ purchaseId: purchase2.id });
    expect(status2.activeIntents[0]?.status).toBe('blocked');
    expect(status2.activeIntents[0]?.reason).toBe('original_dse_rejected');

    // Facturador electrónico bloqueado
    const eProvider = await caller.providers.create({
      name: 'Facturador Electrónico SAS',
      taxId: '900555666',
      taxIdTypeCode: '31',
      isElectronicInvoicer: true,
    });
    const p3 = await caller.purchases.create({
      providerId: eProvider.id,
      items: [{ productId: product.id, unitId, quantity: 1, costPerUnit: 15000 }],
    });
    await expect(caller.purchases.emitSupportDocument({ purchaseId: p3.id })).rejects.toThrow(
      /Electronic invoicer/i
    );

    // Ciudad con código no DANE ('BOG') bloqueada
    const badDept = await caller.departments.create({
      countryId: country!.id,
      name: 'Cundinamarca Bad',
      code: 'CUN',
    });
    const badCity = await caller.cities.create({
      departmentId: badDept!.id,
      name: 'Bogotá Bad',
      code: 'BOG',
    });
    const badAddrProvider = await caller.providers.create({
      name: 'Proveedor Sin DANE',
      taxId: '800197268-4',
      taxIdTypeCode: '31',
      isElectronicInvoicer: false,
      address: 'Calle 1',
      postalCode: '110111',
      cityId: badCity!.id,
    });
    const p4 = await caller.purchases.create({
      providerId: badAddrProvider.id,
      items: [{ productId: product.id, unitId, quantity: 1, costPerUnit: 15000 }],
    });
    await expect(caller.purchases.emitSupportDocument({ purchaseId: p4.id })).rejects.toThrow(
      /DANE/i
    );
  });

  it('aísla sedes pareadas, excluye DSE del cierre de caja diario, deriva crédito desde CxP y maneja devolución total vs parcial sobre DSE bloqueado', async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const { db, ctx, caller, tenantId, provider, unitId, product } =
      await setupCoTenantWithDseRange(server);

    // 1. DSE a crédito vinculado a factura por pagar (CxP) -> creditDueDate poblado
    const creditPurchase = await caller.purchases.create({
      providerId: provider.id,
      items: [{ productId: product.id, unitId, quantity: 2, costPerUnit: 15000 }],
    });
    db.insert(providerPayableInvoices)
      .values({
        id: 'payable-dse-credit-1',
        tenantId,
        siteId: ctx.siteId!,
        providerId: provider.id,
        purchaseId: creditPurchase.id,
        kind: 'invoice',
        documentNumber: 'CXP-1',
        issuedAt: '2026-04-01T10:00:00.000Z',
        dueAt: '2026-05-01T10:00:00.000Z',
        amount: 30000,
        createdBy: ctx.user!.id,
      })
      .run();

    const creditEmit = await caller.purchases.emitSupportDocument({
      purchaseId: creditPurchase.id,
    });
    const creditIntentRow = db
      .select()
      .from(fiscalEmissionIntents)
      .where(eq(fiscalEmissionIntents.id, creditEmit.intentId!))
      .get()!;
    const creditPayload = creditIntentRow.payload as {
      adapterInput: { creditDueDate?: string };
    };
    expect(creditPayload.adapterInput.creditDueDate).toBe('2026-05-01');

    // Materializar DSE y confirmar exclusión en comprehensive-day-close vs inclusión en ventana general
    await materializeNextFiscalEmissionIntent({
      db,
      tenantId,
      log: { warn: () => {}, debug: () => {} },
    });
    const dseRow = db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.purchaseId, creditPurchase.id))
      .get()!;
    const bogotaDay = new Intl.DateTimeFormat('en-CA', {
      timeZone: 'America/Bogota',
    }).format(new Date(dseRow.emittedAt));
    const dayClose = await computeComprehensiveDayCloseReport(db, { tenantId, date: bogotaDay });
    expect(dayClose.fiscal.total).toBe(0);
    const utcDay = dseRow.emittedAt.slice(0, 10);
    const generalDocs = db
      .select({ id: fiscalDocuments.id })
      .from(fiscalDocuments)
      .where(
        fiscalDocumentsInWindow(tenantId, `${utcDay}T00:00:00.000Z`, `${utcDay}T23:59:59.999Z`)
      )
      .all();
    expect(generalDocs.some(d => d.id === dseRow.id)).toBe(true);

    // 2. Devolución total de una sola vez vs devolución parcial sobre DSE bloqueado
    db.update(fiscalNumberingResolutions)
      .set({ status: 'retired', isActive: false })
      .where(eq(fiscalNumberingResolutions.kind, 'DSE'))
      .run();

    const pFull = await caller.purchases.create({
      providerId: provider.id,
      items: [{ productId: product.id, unitId, quantity: 2, costPerUnit: 15000 }],
    });
    const fullEmit = await caller.purchases.emitSupportDocument({ purchaseId: pFull.id });
    expect(fullEmit.intentStatus).toBe('blocked');
    const pFullDetail = await caller.purchases.getById({ id: pFull.id });
    await caller.purchases.returnPurchase({
      id: pFull.id,
      reason: 'Devolución total antes de emitir',
      items: [{ purchaseItemId: pFullDetail.items[0]!.id, quantity: 2 }],
    });
    expect(
      db
        .select()
        .from(fiscalEmissionIntents)
        .where(eq(fiscalEmissionIntents.id, fullEmit.intentId!))
        .get()
    ).toBeUndefined();

    const pPartial = await caller.purchases.create({
      providerId: provider.id,
      items: [{ productId: product.id, unitId, quantity: 3, costPerUnit: 15000 }],
    });
    const partialEmit = await caller.purchases.emitSupportDocument({ purchaseId: pPartial.id });
    expect(partialEmit.intentStatus).toBe('blocked');
    const pPartialDetail = await caller.purchases.getById({ id: pPartial.id });
    await caller.purchases.returnPurchase({
      id: pPartial.id,
      reason: 'Devolución parcial sobre DSE bloqueado',
      items: [{ purchaseItemId: pPartialDetail.items[0]!.id, quantity: 1 }],
    });
    const partialIntents = db
      .select()
      .from(fiscalEmissionIntents)
      .where(eq(fiscalEmissionIntents.purchaseId, pPartial.id))
      .all();
    expect(partialIntents.some(i => i.kind === 'DSE' && i.status === 'blocked')).toBe(true);
    expect(partialIntents.some(i => i.kind === 'NADS')).toBe(true);

    // 3. Aislamiento por sede pareada
    const existingSite = db.select().from(sites).where(eq(sites.id, ctx.siteId!)).get()!;
    const site2 = await caller.sites.create({
      companyId: existingSite.companyId,
      name: 'Sucursal Norte',
    });
    const device2 = await registerDevice(db, {
      tenantId,
      userId: ctx.user!.id,
      kind: 'web',
      name: 'Site 2 Register',
    });
    const site2Caller = appRouter.createCaller({
      ...ctx,
      siteId: site2.id,
      pairedSiteId: site2.id,
      req: {
        ...ctx.req,
        headers: makeEnvelopeHeadersProxy({
          getDeviceId: () => device2.deviceId,
          getSiteId: () => site2.id,
        }),
      } as unknown as Context['req'],
    });

    await expect(
      site2Caller.purchases.emitSupportDocument({ purchaseId: pPartial.id })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    await expect(
      site2Caller.purchases.querySupportDocumentStatus({ purchaseId: pPartial.id })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    await expect(
      site2Caller.purchases.refreshSupportDocumentStatus({ purchaseId: pPartial.id })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    await expect(
      site2Caller.purchases.getSupplierXml({ purchaseId: pPartial.id })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    await expect(
      site2Caller.reports.fiscal.retryIntent({ intentId: partialEmit.intentId! })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    const site2Intents = await site2Caller.reports.fiscal.listIntents({});
    expect(site2Intents.items.some(i => i.purchaseId === pPartial.id)).toBe(false);
  });

  it('excluye NADS de compra anulada del cierre de caja diario y del resumen matutino', async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const { db, ctx, caller, tenantId, provider, unitId, product } =
      await setupCoTenantWithDseRange(server);

    const purchase = await caller.purchases.create({
      providerId: provider.id,
      items: [{ productId: product.id, unitId, quantity: 2, costPerUnit: 25000 }],
    });
    await caller.purchases.emitSupportDocument({ purchaseId: purchase.id });
    await materializeNextFiscalEmissionIntent({
      db,
      tenantId,
      log: { warn: () => {}, debug: () => {} },
    });

    const dseRow = db
      .select()
      .from(fiscalDocuments)
      .where(and(eq(fiscalDocuments.purchaseId, purchase.id), eq(fiscalDocuments.kind, 'DSE')))
      .get()!;
    db.update(fiscalDocuments)
      .set({ status: 'accepted' })
      .where(eq(fiscalDocuments.id, dseRow.id))
      .run();

    const bogotaDay = new Intl.DateTimeFormat('en-CA', {
      timeZone: 'America/Bogota',
    }).format(new Date(dseRow.emittedAt));

    // Sellar el cierre del día antes de anular la compra
    await signDayClose(db, {
      tenantId,
      date: bogotaDay,
      actorId: ctx.user!.id,
      operationId: 'op-sign-dse-nads-void',
    });

    // Anular compra -> genera NADS con source='void' y purchaseId != null
    await caller.purchases.void({ id: purchase.id, reason: 'Anulación de prueba' });
    await materializeNextFiscalEmissionIntent({
      db,
      tenantId,
      log: { warn: () => {}, debug: () => {} },
    });

    const nadsRow = db
      .select()
      .from(fiscalDocuments)
      .where(and(eq(fiscalDocuments.purchaseId, purchase.id), eq(fiscalDocuments.kind, 'NADS')))
      .get()!;
    expect(nadsRow).toBeDefined();
    expect(nadsRow.source).toBe('void');
    db.update(fiscalDocuments)
      .set({ status: 'accepted' })
      .where(eq(fiscalDocuments.id, nadsRow.id))
      .run();

    const dayClose = await computeComprehensiveDayCloseReport(db, { tenantId, date: bogotaDay });
    expect(dayClose.fiscal.total).toBe(0);
    expect(dayClose.fiscal.totalAmount).toBe(0);

    // Mañana del día siguiente en Bogotá (07:00 -05:00 = 12:00Z del día siguiente)
    const nextDay = new Date(`${bogotaDay}T12:00:00.000Z`);
    nextDay.setUTCDate(nextDay.getUTCDate() + 1);
    const recap = await computeMorningRecap(db, tenantId, nextDay);
    expect(recap.fiscal?.accepted).toBe(0);
    expect(recap.fiscal?.inProgress).toBe(0);
  });

  it('rechaza emitir DSE en una compra que ya tiene XML o CUFE de proveedor aunque isElectronicInvoicer sea nulo', async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const { caller, city, unitId, product } = await setupCoTenantWithDseRange(server);

    const unsetProvider = await caller.providers.create({
      name: 'Proveedor Sin Bandera Facturador',
      taxId: '900555666-1',
      taxIdTypeCode: '31',
      isElectronicInvoicer: null,
      address: 'Calle 10 # 5-20',
      postalCode: '110111',
      cityId: city!.id,
    });

    const cufe = 'c3'.repeat(48);
    const supplierXml = `<?xml version="1.0" encoding="UTF-8"?>
<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2"
  xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2"
  xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
  <cbc:ID>FE-8801</cbc:ID>
  <cbc:UUID schemeName="CUFE-SHA384">${cufe}</cbc:UUID>
  <cbc:IssueDate>2026-11-26</cbc:IssueDate>
  <cbc:DocumentCurrencyCode>COP</cbc:DocumentCurrencyCode>
  <cac:AccountingSupplierParty><cac:Party><cac:PartyTaxScheme>
    <cbc:RegistrationName>Proveedor Sin Bandera Facturador</cbc:RegistrationName>
    <cbc:CompanyID schemeID="1" schemeName="31">900555666</cbc:CompanyID>
  </cac:PartyTaxScheme></cac:Party></cac:AccountingSupplierParty>
  <cac:AccountingCustomerParty><cac:Party><cac:PartyTaxScheme>
    <cbc:RegistrationName>Mi Tienda</cbc:RegistrationName>
    <cbc:CompanyID schemeID="3" schemeName="31">900373115</cbc:CompanyID>
  </cac:PartyTaxScheme></cac:Party></cac:AccountingCustomerParty>
  <cac:TaxTotal><cbc:TaxAmount currencyID="COP">0.00</cbc:TaxAmount></cac:TaxTotal>
  <cac:LegalMonetaryTotal>
    <cbc:LineExtensionAmount currencyID="COP">15000.00</cbc:LineExtensionAmount>
    <cbc:PayableAmount currencyID="COP">15000.00</cbc:PayableAmount>
  </cac:LegalMonetaryTotal>
  <cac:InvoiceLine>
    <cbc:ID>1</cbc:ID>
    <cbc:InvoicedQuantity unitCode="EA">1</cbc:InvoicedQuantity>
    <cbc:LineExtensionAmount currencyID="COP">15000.00</cbc:LineExtensionAmount>
    <cac:Item><cbc:Description>Café en grano</cbc:Description></cac:Item>
  </cac:InvoiceLine>
</Invoice>`;

    const purchase = await caller.purchases.create({
      providerId: unsetProvider.id,
      supplierXml,
      items: [{ productId: product.id, unitId, quantity: 1, costPerUnit: 15000 }],
    });

    await expect(
      caller.purchases.emitSupportDocument({ purchaseId: purchase.id })
    ).rejects.toMatchObject({
      code: 'CONFLICT',
    });
  });

  it('materializa un intento NADS más antiguo tras auto-aprovisionar el rango con un NADS posterior', async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const { db, caller, tenantId, provider, unitId, product } =
      await setupCoTenantWithDseRange(server);

    // Compra A y Compra B con DSE materializados
    const pA = await caller.purchases.create({
      providerId: provider.id,
      items: [{ productId: product.id, unitId, quantity: 2, costPerUnit: 15000 }],
    });
    const pB = await caller.purchases.create({
      providerId: provider.id,
      items: [{ productId: product.id, unitId, quantity: 2, costPerUnit: 15000 }],
    });
    await caller.purchases.emitSupportDocument({ purchaseId: pA.id });
    await caller.purchases.emitSupportDocument({ purchaseId: pB.id });
    await materializeNextFiscalEmissionIntent({
      db,
      tenantId,
      log: { warn: () => {}, debug: () => {} },
    });
    await materializeNextFiscalEmissionIntent({
      db,
      tenantId,
      log: { warn: () => {}, debug: () => {} },
    });

    const dseA = db
      .select()
      .from(fiscalDocuments)
      .where(and(eq(fiscalDocuments.purchaseId, pA.id), eq(fiscalDocuments.kind, 'DSE')))
      .get()!;
    const dseB = db
      .select()
      .from(fiscalDocuments)
      .where(and(eq(fiscalDocuments.purchaseId, pB.id), eq(fiscalDocuments.kind, 'DSE')))
      .get()!;

    // DSE B aceptado; DSE A aún pendiente de CUDS y su outbox pausado para evitar auto-aceptación
    db.update(fiscalDocuments)
      .set({ status: 'pending', cufe: `pending-${dseA.id}` })
      .where(eq(fiscalDocuments.id, dseA.id))
      .run();
    db.update(fiscalOutbox)
      .set({ nextRetryAt: '2099-01-01T00:00:00.000Z' })
      .where(eq(fiscalOutbox.fiscalDocumentId, dseA.id))
      .run();
    db.update(fiscalDocuments)
      .set({ status: 'accepted', cufe: 'e5'.repeat(48) })
      .where(eq(fiscalDocuments.id, dseB.id))
      .run();

    // Encolar NADS A con fecha D (2026-11-20) y NADS B con fecha D+2 (2026-11-22)
    await caller.purchases.void({ id: pA.id, reason: 'Anulación A' });

    const nadsIntentA = db
      .select()
      .from(fiscalEmissionIntents)
      .where(
        and(eq(fiscalEmissionIntents.purchaseId, pA.id), eq(fiscalEmissionIntents.kind, 'NADS'))
      )
      .get()!;
    const dayD = '2026-11-20T15:00:00.000Z';
    const dayDPlus2 = '2026-11-22T15:00:00.000Z';
    db.update(fiscalEmissionIntents)
      .set({
        status: 'queued',
        nextRetryAt: new Date(0).toISOString(),
        payload: { ...(nadsIntentA.payload as Record<string, unknown>), requestedAt: dayD },
      })
      .where(eq(fiscalEmissionIntents.id, nadsIntentA.id))
      .run();

    // NADS A aún no puede materializarse porque DSE A aún no tiene CUDS
    await materializeNextFiscalEmissionIntent({
      db,
      tenantId,
      log: { warn: () => {}, debug: () => {} },
    });
    const pendingIntentA = db
      .select()
      .from(fiscalEmissionIntents)
      .where(eq(fiscalEmissionIntents.id, nadsIntentA.id))
      .get()!;
    expect(pendingIntentA.status).not.toBe('materialized');

    // Ahora se anula B (fecha D+2) y su NADS B auto-aprovisiona el rango NADS
    await caller.purchases.void({ id: pB.id, reason: 'Anulación B' });
    const nadsIntentB = db
      .select()
      .from(fiscalEmissionIntents)
      .where(
        and(eq(fiscalEmissionIntents.purchaseId, pB.id), eq(fiscalEmissionIntents.kind, 'NADS'))
      )
      .get()!;
    if (nadsIntentB.status !== 'materialized') {
      db.update(fiscalEmissionIntents)
        .set({
          payload: { ...(nadsIntentB.payload as Record<string, unknown>), requestedAt: dayDPlus2 },
        })
        .where(eq(fiscalEmissionIntents.id, nadsIntentB.id))
        .run();
      await materializeNextFiscalEmissionIntent({
        db,
        tenantId,
        log: { warn: () => {}, debug: () => {} },
      });
    }

    const nadsDocB = db
      .select()
      .from(fiscalDocuments)
      .where(and(eq(fiscalDocuments.purchaseId, pB.id), eq(fiscalDocuments.kind, 'NADS')))
      .get();
    expect(nadsDocB).toBeDefined();

    // Ahora DSE A es aceptado con CUDS real y NADS A (con fecha anterior D) vuelve a ser elegible
    db.update(fiscalDocuments)
      .set({ status: 'accepted', cufe: 'd4'.repeat(48) })
      .where(eq(fiscalDocuments.id, dseA.id))
      .run();
    db.update(fiscalEmissionIntents)
      .set({ status: 'queued', nextRetryAt: new Date(0).toISOString() })
      .where(eq(fiscalEmissionIntents.id, nadsIntentA.id))
      .run();

    await materializeNextFiscalEmissionIntent({
      db,
      tenantId,
      log: { warn: () => {}, debug: () => {} },
    });

    const updatedIntentA = db
      .select()
      .from(fiscalEmissionIntents)
      .where(eq(fiscalEmissionIntents.id, nadsIntentA.id))
      .get()!;
    expect(updatedIntentA.status).toBe('materialized');
    const nadsDocA = db
      .select()
      .from(fiscalDocuments)
      .where(and(eq(fiscalDocuments.purchaseId, pA.id), eq(fiscalDocuments.kind, 'NADS')))
      .get();
    expect(nadsDocA).toBeDefined();
  });
});
