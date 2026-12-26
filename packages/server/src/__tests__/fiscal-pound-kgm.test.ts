import type Database from 'better-sqlite3';
import { randomUUID } from 'node:crypto';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { closeDatabase, getDatabase, initDatabase } from '../db/index.js';
import {
  cashSessions,
  fiscalDocumentItems,
  fiscalDocuments,
  fiscalEmissionIntents,
  fiscalNumberingResolutions,
  inventoryBalances,
  products,
  saleItems,
  saleReturnItems,
  sales,
  sites,
  tenantLocaleSettings,
  tenants,
  unitXProduct,
  units,
  users,
  vatRates,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { roundMoney } from '../lib/money.js';
import { registerDevice } from '../services/devices/devicesService.js';
import { toAdapterLines } from '../services/fiscal/orchestrator/tax-lines.js';
import { resolveFiscalDocumentSnapshot } from '../services/fiscal/orchestrator/snapshots.js';
import { resolveLegacyFiscalUnitMeasureCodes } from '../services/fiscal/orchestrator/legacy-unit-code.js';
import { buildColombiaUbl21DraftXml } from '../services/fiscal/packs/co/ubl21-xml.js';
import { buildConcepto } from '../services/fiscal/packs/mx/cfdi40-xml/concepto.js';
import { buildDetalleItem } from '../services/fiscal/packs/cl/dte10-xml/nodes.js';
import {
  buildPreviewData,
  DEFAULT_RECEIPT_RENDER_LABELS,
  renderReceipt,
  renderReceiptPlainText,
} from '../services/receipt-renderer/index.js';

const MIGRATIONS = resolve(import.meta.dirname, '../db/migrations');

function migrationsPrefix(upToIdx: number): string {
  const dir = mkdtempSync(join(tmpdir(), `puntovivo-mig-prefix-${upToIdx}-`));
  const metaDir = join(dir, 'meta');
  mkdirSync(metaDir, { recursive: true });
  const journal = JSON.parse(readFileSync(join(MIGRATIONS, 'meta/_journal.json'), 'utf8')) as {
    version: string;
    dialect: string;
    entries: Array<{
      idx: number;
      tag: string;
      version: string;
      when: number;
      breakpoints: boolean;
    }>;
  };
  const sliced = journal.entries.filter(entry => entry.idx <= upToIdx);
  for (const entry of sliced) {
    cpSync(join(MIGRATIONS, `${entry.tag}.sql`), join(dir, `${entry.tag}.sql`));
  }
  writeFileSync(
    join(metaDir, '_journal.json'),
    JSON.stringify({ ...journal, entries: sliced }, null, 2)
  );
  return dir;
}

describe('conversión fiscal KGM/GRM de la libra de 500 g, notas crédito y recibos', () => {
  let server: PuntovivoServer;
  let tenantId: string;
  let userId: string;
  let siteId: string;
  let vat0Id: string;
  let cashSessionId: string;
  let resolutionId: string;
  let testDeviceId: string;
  let lbUnitId: string;
  let lbiUnitId: string;
  let microMassUnitId: string;

  const makeContext = (): Context =>
    ({
      req: {
        server: server.app,
        headers: {
          'x-device-id': testDeviceId,
          'x-puntovivo-envelope': JSON.stringify({
            operationId: randomUUID(),
            idempotencyKey: randomUUID(),
            clientCreatedAt: new Date().toISOString(),
          }),
        },
        user: { userId, email: 'admin@localhost', role: 'admin', tenantId },
        jwtVerify: async () => {},
      },
      res: {},
      db: getDatabase(),
      user: { id: userId, email: 'admin@localhost', role: 'admin', tenantId },
      tenantId,
      siteId,
    }) as unknown as Context;

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const now = new Date().toISOString();

    const admin = db.select().from(users).where(eq(users.email, 'admin@localhost')).get()!;
    tenantId = admin.tenantId;
    userId = admin.id;
    const site = db.select().from(sites).where(eq(sites.tenantId, tenantId)).get()!;
    siteId = site.id;

    // Habilita facturación electrónica CO y configura locale CO/COP
    const tenant = db.select().from(tenants).where(eq(tenants.id, tenantId)).get()!;
    db.update(tenants)
      .set({
        settings: {
          ...((tenant.settings as Record<string, unknown>) ?? {}),
          fiscal_dian_enabled: true,
          fiscal: {
            co: {
              nit: '900373115-3',
              softwareId: 'sw-pound-test',
              softwarePin: '12301',
            },
          },
        },
        updatedAt: now,
      })
      .where(eq(tenants.id, tenantId))
      .run();

    db.insert(tenantLocaleSettings)
      .values({
        tenantId,
        countryCode: 'CO',
        currencyOverride: 'COP',
        localeOverride: 'es-CO',
        updatedAt: now,
      })
      .onConflictDoNothing()
      .run();

    // Crea resoluciones fiscales activas (DEE + NC) para emisión de pruebas
    resolutionId = nanoid();
    db.insert(fiscalNumberingResolutions)
      .values([
        {
          id: resolutionId,
          tenantId,
          siteId,
          kind: 'DEE',
          resolutionNumber: '18764000001234',
          prefix: 'SETP',
          fromNumber: 990000001,
          toNumber: 995000000,
          currentNumber: 990000000,
          validFrom: '2025-01-01',
          validUntil: '2028-12-31',
          technicalKey: 'tech-key-pound-test',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: nanoid(),
          tenantId,
          siteId,
          kind: 'NC',
          resolutionNumber: '18764000001235',
          prefix: 'NC',
          fromNumber: 1,
          toNumber: 10000,
          currentNumber: 0,
          validFrom: '2025-01-01',
          validUntil: '2028-12-31',
          technicalKey: null,
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();

    const allVats = db.select().from(vatRates).where(eq(vatRates.tenantId, tenantId)).all();
    vat0Id = allVats.find(v => v.rate === 0)?.id ?? allVats[0]!.id;

    const registration = await registerDevice(db, {
      tenantId,
      userId,
      kind: 'web',
      name: 'fiscal-pound-kgm.test',
    });
    testDeviceId = registration.deviceId;

    const lb = db
      .select()
      .from(units)
      .where(and(eq(units.tenantId, tenantId), eq(units.abbreviation, 'LB')))
      .get()!;
    lbUnitId = lb.id;

    const caller = appRouter.createCaller(makeContext());
    const lbi = await caller.units.create({
      name: 'Libra inglesa',
      abbreviation: 'LBI',
      isActive: true,
    });
    lbiUnitId = lbi.id;

    const micro = await caller.units.create({
      name: 'Pizca 0.25 g',
      abbreviation: 'PZC',
      dimension: 'mass',
      referenceFactor: 0.25,
      isActive: true,
    });
    microMassUnitId = micro.id;

    cashSessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: cashSessionId,
        tenantId,
        siteId,
        cashierId: userId,
        registerName: 'caja-pound-test',
        openingFloat: 100000,
        openingCountDenominations: [],
        expectedBalance: 100000,
        status: 'open',
        openedAt: now,
        createdAt: now,
        updatedAt: now,
      })
      .run();
  });

  afterAll(async () => {
    await server.close();
  });

  it('serializa 500 g LB como KGM en DIAN UBL 2.1, CFDI 4.0 y DTE 1.0 con descuentos e IVA', () => {
    const adapterLines = toAdapterLines([
      {
        lineNumber: 1,
        productId: 'prod-1',
        productName: 'Carne de res',
        productSku: 'CARNE-1',
        unitStandardCode: 'KGM',
        unitFiscalFactor: 0.5,
        quantity: 1.5,
        unitPrice: 15000,
        discountAmount: 2250,
        taxRate: 19,
        taxKind: 'iva',
        taxAmount: 3233.19,
        lineTotal: 20250,
      },
    ]);

    expect(adapterLines[0]!.unitMeasureCode).toBe('KGM');
    expect(adapterLines[0]!.quantity).toBe(0.75);
    expect(adapterLines[0]!.unitPrice).toBe(30000);

    // DIAN UBL 2.1
    const ublXml = buildColombiaUbl21DraftXml(
      {
        tenantId,
        source: 'sale',
        sourceId: 'sale-ubl-demo',
        kind: 'DEE',
        environment: '2',
        issueDate: '2026-12-26',
        issueTime: '10:00:00-05:00',
        issuerNit: '900373115-3',
        issuerName: 'Carnicería Demo',
        currencyCode: 'COP',
        localeCode: 'es-CO',
        resolution: {
          id: resolutionId,
          resolutionNumber: '18764000001234',
          prefix: 'SETP',
          technicalKey: 'tech-key-pound-test',
          consecutive: 990000001,
          documentNumber: 'SETP990000001',
        },
        buyer: {
          taxId: '222222222222',
          taxIdTypeCode: '13',
          name: 'Consumidor final',
          email: null,
          address: null,
          city: null,
          department: null,
          country: 'CO',
        },
        lines: adapterLines,
        subtotal: roundMoney(20250 - 3233.19),
        ivaAmount: 3233.19,
        incAmount: 0,
        icaAmount: 0,
        discountAmount: 0,
        totalAmount: 20250,
        paymentMethod: 'cash',
      },
      'cufe-demo-value'
    );
    expect(ublXml).toContain('unitCode="KGM"');
    expect(ublXml).toContain('>0.75</cbc:InvoicedQuantity>');
    expect(ublXml).not.toContain('unitCode="LBR"');

    // CFDI 4.0
    const concepto = buildConcepto(adapterLines[0]!);
    expect(concepto['@_ClaveUnidad']).toBe('KGM');
    expect(Number(concepto['@_Cantidad'])).toBe(0.75);

    // DTE 1.0 (pesos enteros en PrcItem)
    const detalle = buildDetalleItem(adapterLines[0]!, 1);
    expect(detalle.UnmdItem).toBe('kg');
    expect(detalle.QtyItem).toBe(0.75);
    expect(Number.isInteger(detalle.PrcItem)).toBe(true);
  });

  it('congela KGM x 0.5 en ventas de libra de 500 g, GRM en masas < 100 g, LBR en LBI y mantiene paridad en devoluciones y anulaciones', async () => {
    const db = getDatabase();
    const caller = appRouter.createCaller(makeContext());
    const now = new Date().toISOString();

    const makeProduct = async (
      name: string,
      unitId: string,
      price: number,
      vatId: string
    ): Promise<string> => {
      const id = nanoid();
      db.insert(products)
        .values({
          id,
          tenantId,
          sku: `SKU-${nanoid(6)}`,
          name,
          price,
          cost: roundMoney(price * 0.5),
          vatRateId: vatId,
          sellByFraction: true,
          fractionStep: 0.001,
          fractionMinimum: 0.001,
          isActive: true,
          createdAt: now,
          updatedAt: now,
        })
        .run();
      db.insert(unitXProduct)
        .values({
          id: nanoid(),
          productId: id,
          unitId,
          equivalence: 1,
          price,
          isBase: true,
          createdAt: now,
          updatedAt: now,
        })
        .run();
      db.insert(inventoryBalances)
        .values({
          id: nanoid(),
          tenantId,
          siteId,
          productId: id,
          onHand: 100,
          createdAt: now,
          updatedAt: now,
        })
        .run();
      return id;
    };

    const beefId = await makeProduct('Carne 500g', lbUnitId, 15000, vat0Id);
    const spiceId = await makeProduct('Especia 0.25g', microMassUnitId, 2000, vat0Id);
    const intlBeefId = await makeProduct('Carne LBI', lbiUnitId, 15000, vat0Id);

    // 1. Venta en libra de 500 g (2 lb = 1 KGM) + especia 0.25 g (0.001 -> 0.00025 GRM) + LBI (1 LBR)
    const sale = await appRouter.createCaller(makeContext()).sales.create({
      status: 'completed',
      items: [
        { productId: beefId, unitId: lbUnitId, quantity: 2, unitPrice: 15000, discount: 0 },
        {
          productId: spiceId,
          unitId: microMassUnitId,
          quantity: 0.001,
          unitPrice: 2000,
          discount: 0,
        },
        { productId: intlBeefId, unitId: lbiUnitId, quantity: 1, unitPrice: 15000, discount: 0 },
      ],
      payments: [{ method: 'cash', amount: 45002 }],
    });

    const persistedItems = db.select().from(saleItems).where(eq(saleItems.saleId, sale.id)).all();
    const beefLine = persistedItems.find(i => i.productId === beefId)!;
    const spiceLine = persistedItems.find(i => i.productId === spiceId)!;
    const intlLine = persistedItems.find(i => i.productId === intlBeefId)!;

    expect(beefLine.unitStandardCode).toBe('KGM');
    expect(beefLine.unitFiscalFactor).toBe(0.5);
    expect(spiceLine.unitStandardCode).toBe('GRM');
    expect(spiceLine.unitFiscalFactor).toBe(0.25);
    expect(intlLine.unitStandardCode).toBe('LBR');
    expect(intlLine.unitFiscalFactor).toBeNull();

    const doc = db
      .select()
      .from(fiscalDocuments)
      .where(
        and(
          eq(fiscalDocuments.tenantId, tenantId),
          eq(fiscalDocuments.source, 'sale'),
          eq(fiscalDocuments.sourceId, sale.id)
        )
      )
      .get();
    expect(doc).toBeDefined();
    const docItems = db
      .select()
      .from(fiscalDocumentItems)
      .where(eq(fiscalDocumentItems.fiscalDocumentId, doc!.id))
      .all();
    const beefDocItem = docItems.find(i => i.productId === beefId)!;
    const spiceDocItem = docItems.find(i => i.productId === spiceId)!;
    const intlDocItem = docItems.find(i => i.productId === intlBeefId)!;

    expect(beefDocItem.unitMeasureCode).toBe('KGM');
    expect(beefDocItem.quantity).toBe(1);
    expect(beefDocItem.unitPrice).toBe(30000);
    expect(beefDocItem.lineTotal).toBe(30000);

    expect(spiceDocItem.unitMeasureCode).toBe('GRM');
    expect(spiceDocItem.quantity).toBe(0.00025);

    expect(intlDocItem.unitMeasureCode).toBe('LBR');
    expect(intlDocItem.quantity).toBe(1);

    // 2. Edita la unidad LB después de la venta y devuelve 1 lb -> nota crédito sigue en 0.5 KGM
    await caller.units.update({ id: lbUnitId, referenceFactor: 600 });
    try {
      const partial = await appRouter.createCaller(makeContext()).sales.returnSale({
        id: sale.id,
        reason: 'Devolución parcial libra',
        items: [{ saleItemId: beefLine.id, quantity: 1 }],
      });
      const partialReturnId = partial.returnId!;
      expect(partialReturnId).toBeDefined();
      const retItems = db
        .select()
        .from(saleReturnItems)
        .where(eq(saleReturnItems.saleReturnId, partialReturnId))
        .all();
      expect(retItems[0]?.unitStandardCode).toBe('KGM');
      expect(retItems[0]?.unitFiscalFactor).toBe(0.5);

      const retDoc = db
        .select()
        .from(fiscalDocuments)
        .where(
          and(
            eq(fiscalDocuments.tenantId, tenantId),
            eq(fiscalDocuments.source, 'return'),
            eq(fiscalDocuments.sourceId, partialReturnId)
          )
        )
        .get();
      expect(retDoc).toBeDefined();
      const retDocItems = db
        .select()
        .from(fiscalDocumentItems)
        .where(eq(fiscalDocumentItems.fiscalDocumentId, retDoc!.id))
        .all();
      expect(retDocItems[0]?.unitMeasureCode).toBe('KGM');
      expect(retDocItems[0]?.quantity).toBe(0.5);
      expect(retDocItems[0]?.unitPrice).toBe(30000);
    } finally {
      await caller.units.update({
        id: lbUnitId,
        dimension: 'mass',
        standardCode: null,
        referenceFactor: 500,
      });
    }

    // 3. Anulación (void) de una venta de 1 lb también emite 0.5 KGM
    const voidTarget = await appRouter.createCaller(makeContext()).sales.create({
      status: 'completed',
      items: [{ productId: beefId, unitId: lbUnitId, quantity: 1, unitPrice: 15000, discount: 0 }],
      payments: [{ method: 'cash', amount: 15000 }],
    });
    await appRouter
      .createCaller(makeContext())
      .sales.void({ id: voidTarget.id, reason: 'Error de prueba' });
    const voidDoc = db
      .select()
      .from(fiscalDocuments)
      .where(
        and(
          eq(fiscalDocuments.tenantId, tenantId),
          eq(fiscalDocuments.source, 'void'),
          eq(fiscalDocuments.sourceId, voidTarget.id)
        )
      )
      .get();
    expect(voidDoc).toBeDefined();
    const voidDocItems = db
      .select()
      .from(fiscalDocumentItems)
      .where(eq(fiscalDocumentItems.fiscalDocumentId, voidDoc!.id))
      .all();
    expect(voidDocItems[0]?.unitMeasureCode).toBe('KGM');
    expect(voidDocItems[0]?.quantity).toBe(0.5);
    expect(voidDocItems[0]?.unitPrice).toBe(30000);
  });

  it('mantiene factor 1 y código original al devolver ventas heredadas con unitStandardCode nulo o LBR tras cambiar LB a 500 g', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();

    const prodId = nanoid();
    db.insert(products)
      .values({
        id: prodId,
        tenantId,
        sku: `SKU-LEG-${nanoid(6)}`,
        name: 'Carne heredada',
        price: 15000,
        cost: 8000,
        vatRateId: vat0Id,
        sellByFraction: true,
        fractionStep: 0.001,
        fractionMinimum: 0.001,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(unitXProduct)
      .values({
        id: nanoid(),
        productId: prodId,
        unitId: lbUnitId,
        equivalence: 1,
        price: 15000,
        isBase: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(inventoryBalances)
      .values({
        id: nanoid(),
        tenantId,
        siteId,
        productId: prodId,
        onHand: 50,
        createdAt: now,
        updatedAt: now,
      })
      .run();

    // Inserta venta heredada previa a 0128: una línea con LBR explícito y otra con unitStandardCode NULL,
    // ambas con unitFiscalFactor NULL, más documento fiscal original emitido con LBR.
    const legacySaleId = nanoid();
    db.insert(sales)
      .values({
        id: legacySaleId,
        tenantId,
        cashSessionId,
        saleNumber: `LEG-${nanoid(6)}`,
        status: 'completed',
        subtotal: 30000,
        taxAmount: 0,
        discountAmount: 0,
        total: 30000,
        currencyCode: 'COP',
        createdBy: userId,
        createdAt: now,
        updatedAt: now,
      })
      .run();

    const itemNullCodeId = `a-null-${nanoid(6)}`;
    const itemLbrCodeId = `b-lbr-${nanoid(6)}`;
    db.insert(saleItems)
      .values([
        {
          id: itemNullCodeId,
          saleId: legacySaleId,
          productId: prodId,
          productNameSnapshot: 'Carne heredada',
          productSkuSnapshot: 'SKU-LEG',
          quantity: 1,
          unitPrice: 15000,
          unitId: lbUnitId,
          unitEquivalence: 1,
          unitStandardCode: null,
          unitFiscalFactor: null,
          discount: 0,
          taxRate: 0,
          taxKind: 'iva',
          taxAmount: 0,
          costAtSale: 8000,
          total: 15000,
          currencyCode: 'COP',
          tracksStockSnapshot: true,
        },
        {
          id: itemLbrCodeId,
          saleId: legacySaleId,
          productId: prodId,
          productNameSnapshot: 'Carne heredada',
          productSkuSnapshot: 'SKU-LEG',
          quantity: 1,
          unitPrice: 15000,
          unitId: lbUnitId,
          unitEquivalence: 1,
          unitStandardCode: 'LBR',
          unitFiscalFactor: null,
          discount: 0,
          taxRate: 0,
          taxKind: 'iva',
          taxAmount: 0,
          costAtSale: 8000,
          total: 15000,
          currencyCode: 'COP',
          tracksStockSnapshot: true,
        },
      ])
      .run();

    const origDocId = nanoid();
    db.insert(fiscalDocuments)
      .values({
        id: origDocId,
        tenantId,
        resolutionId,
        source: 'sale',
        sourceId: legacySaleId,
        kind: 'DEE',
        providerId: 'colombia-mock',
        consecutive: 990000099,
        documentNumber: `SETP990000099`,
        cufe: 'cufe-legacy-sale-001',
        status: 'accepted',
        buyerCountryCode: 'CO',
        buyerTaxId: '222222222222',
        buyerTaxIdTypeCode: '13',
        buyerName: 'Consumidor final',
        subtotal: 30000,
        taxAmount: 0,
        discountAmount: 0,
        totalAmount: 30000,
        currencyCode: 'COP',
        localeCode: 'es-CO',
        emittedByUserId: userId,
        emittedAt: now,
      })
      .run();
    // Líneas en orden invertido al de sale_items.id para validar emparejamiento por valor
    db.insert(fiscalDocumentItems)
      .values([
        {
          id: nanoid(),
          fiscalDocumentId: origDocId,
          lineNumber: 1,
          productId: prodId,
          productName: 'Carne heredada',
          productSku: 'SKU-LEG',
          unitMeasureCode: 'LBR',
          quantity: 1,
          unitPrice: 15000,
          discountAmount: 0,
          taxRate: 0,
          taxAmount: 0,
          taxCategoryCode: '01',
          lineTotal: 15000,
        },
        {
          id: nanoid(),
          fiscalDocumentId: origDocId,
          lineNumber: 2,
          productId: prodId,
          productName: 'Carne heredada',
          productSku: 'SKU-LEG',
          unitMeasureCode: 'LBR',
          quantity: 1,
          unitPrice: 15000,
          discountAmount: 0,
          taxRate: 0,
          taxAmount: 0,
          taxCategoryCode: '01',
          lineTotal: 15000,
        },
      ])
      .run();

    // Aunque la unidad LB actual está en 500 g (standardCode: null), el snapshot de anulación
    // debe conservar LBR con factor 1 para ambas líneas históricas.
    const snapshot = await resolveFiscalDocumentSnapshot(db, {
      tenantId,
      source: 'void',
      sourceId: legacySaleId,
      saleId: legacySaleId,
      sale: { subtotal: 30000, taxAmount: 0, discountAmount: 0, total: 30000 },
    });

    expect(snapshot.lines).toHaveLength(2);
    for (const line of snapshot.lines) {
      expect(line.unitStandardCode).toBe('LBR');
      expect(line.unitFiscalFactor ?? 1).toBe(1);
    }

    // Y devolver la línea con unitStandardCode NULL hereda LBR (factor 1), nunca KGM x 0.5
    const ret = await appRouter.createCaller(makeContext()).sales.returnSale({
      id: legacySaleId,
      reason: 'Devolución histórica',
      items: [{ saleItemId: itemNullCodeId, quantity: 1 }],
    });
    const retLine = db
      .select()
      .from(saleReturnItems)
      .where(eq(saleReturnItems.saleReturnId, ret.returnId!))
      .get();
    expect(retLine?.unitStandardCode).toBe('LBR');
    expect(retLine?.unitFiscalFactor).toBeNull();
  });

  it('muestra la unidad física con precisión recortada en recibos HTML, ESC/POS y texto plano', () => {
    const data = buildPreviewData('sale');
    delete data.fiscal;
    data.fiscalDocuments = [];
    data.sale.items = [
      {
        name: 'Carne 1 lb',
        qty: 0.5,
        unitCode: 'KGM',
        unitPrice: 30000,
        taxPercent: 0,
        discount: 0,
        total: 15000,
      },
      {
        name: 'Queso 0.25 lb',
        qty: 0.125,
        unitCode: 'KGM',
        unitPrice: 20000,
        taxPercent: 0,
        discount: 0,
        total: 2500,
      },
      {
        name: 'Pescado báscula',
        qty: 0.227,
        unitCode: 'KGM',
        unitPrice: 30000,
        taxPercent: 0,
        discount: 0,
        total: 6810,
      },
      {
        name: 'Empaque',
        qty: 1,
        unitCode: 'C62',
        unitPrice: 1000,
        taxPercent: 0,
        discount: 0,
        total: 1000,
      },
    ];
    const layout = {
      paperWidth: '80mm' as const,
      blocks: [
        {
          type: 'itemsTable' as const,
          columns: ['name', 'qty', 'unitPrice', 'total'] as Array<
            'name' | 'qty' | 'unitPrice' | 'total'
          >,
        },
      ],
    };

    const rendered = renderReceipt(layout, data);
    const plain = renderReceiptPlainText(layout, data, DEFAULT_RECEIPT_RENDER_LABELS);
    const escposText = Buffer.from(rendered.escpos).toString('latin1');

    for (const surface of [rendered.html, plain, escposText]) {
      expect(surface).toContain('0.5 kg');
      expect(surface).toContain('0.125 kg');
      expect(surface).toContain('0.227 kg');
      expect(surface).toContain('1.00');
      expect(surface).not.toContain('1.00 C62');
    }
  });

  it('registra intento fiscal bloqueado sin abortar sales.create ni voidSale cuando la cantidad escalada redondea a cero', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const tinyUnitId = nanoid();
    db.insert(units)
      .values({
        id: tinyUnitId,
        tenantId,
        name: 'Microgramo prueba',
        abbreviation: `UG_${nanoid(4)}`,
        dimension: 'mass',
        standardCode: null,
        referenceFactor: 0.0001,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();

    const prodId = nanoid();
    db.insert(products)
      .values({
        id: prodId,
        tenantId,
        sku: `SKU-UF-${nanoid(4)}`,
        name: 'Reactivo micro',
        price: 10000,
        cost: 5000,
        vatRateId: vat0Id,
        sellByFraction: true,
        fractionStep: 0.001,
        fractionMinimum: 0.001,
        tracksStock: false,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(unitXProduct)
      .values({
        id: nanoid(),
        productId: prodId,
        unitId: tinyUnitId,
        price: 10000,
        equivalence: 1,
        isBase: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();

    // 0.001 * 0.0001 = 1e-7 -> redondea a 0 en 6 decimales: la venta DEBE completarse con intento bloqueado
    const created = await appRouter.createCaller(makeContext()).sales.create({
      status: 'completed',
      items: [
        { productId: prodId, quantity: 0.001, unitPrice: 10000, unitId: tinyUnitId, discount: 0 },
      ],
      payments: [{ method: 'cash', amount: 10 }],
    });
    expect(created.id).toBeTruthy();

    const saleIntent = db
      .select()
      .from(fiscalEmissionIntents)
      .where(
        and(
          eq(fiscalEmissionIntents.tenantId, tenantId),
          eq(fiscalEmissionIntents.source, 'sale'),
          eq(fiscalEmissionIntents.sourceId, created.id)
        )
      )
      .get();
    expect(saleIntent?.status).toBe('blocked');
    expect(saleIntent?.lastError).toMatchObject({
      code: 'FISCAL_INTENT_BLOCKED',
      details: expect.objectContaining({ errorCode: 'FISCAL_LINE_QUANTITY_UNDERFLOW' }),
    });

    // Anular esa venta también DEBE completarse y registrar intento bloqueado en vez de abortar
    await expect(
      appRouter.createCaller(makeContext()).sales.void({
        id: created.id,
        reason: 'Anulación prueba underflow',
      })
    ).resolves.toBeTruthy();

    const voidIntent = db
      .select()
      .from(fiscalEmissionIntents)
      .where(
        and(
          eq(fiscalEmissionIntents.tenantId, tenantId),
          eq(fiscalEmissionIntents.source, 'void'),
          eq(fiscalEmissionIntents.sourceId, created.id)
        )
      )
      .get();
    expect(voidIntent?.status).toBe('blocked');
    expect(voidIntent?.lastError).toMatchObject({
      code: 'FISCAL_INTENT_BLOCKED',
      details: expect.objectContaining({ errorCode: 'FISCAL_LINE_QUANTITY_UNDERFLOW' }),
    });
  });

  it('conserva precisión de PriceAmount en DIAN UBL 2.1 para factores periódicos (300 g) sin deriva de $1', () => {
    const adapterLines = toAdapterLines([
      {
        lineNumber: 1,
        productId: 'prod-300g',
        productName: 'Queso 300 g',
        productSku: 'Q300',
        unitStandardCode: 'KGM',
        unitFiscalFactor: 0.3,
        quantity: 1000,
        unitPrice: 1000,
        discountAmount: 0,
        taxRate: 0,
        taxKind: 'iva',
        taxAmount: 0,
        lineTotal: 1000000,
      },
    ]);

    const xml = buildColombiaUbl21DraftXml(
      {
        tenantId,
        source: 'sale',
        sourceId: 'sale-ubl-300g',
        kind: 'DEE',
        environment: '2',
        issueDate: '2026-12-26',
        issueTime: '10:00:00-05:00',
        issuerNit: '900373115-3',
        issuerName: 'Quesería Demo',
        currencyCode: 'COP',
        localeCode: 'es-CO',
        resolution: {
          id: resolutionId,
          resolutionNumber: '18764000001234',
          prefix: 'SETP',
          technicalKey: 'tech-key-pound-test',
          consecutive: 990000101,
          documentNumber: 'SETP990000101',
        },
        buyer: {
          taxId: '222222222222',
          taxIdTypeCode: '13',
          name: 'Consumidor final',
          email: null,
          address: null,
          city: null,
          department: null,
          country: 'CO',
        },
        lines: adapterLines,
        subtotal: 1000000,
        ivaAmount: 0,
        incAmount: 0,
        icaAmount: 0,
        discountAmount: 0,
        totalAmount: 1000000,
      },
      'b'.repeat(96),
      { mode: 'dian' }
    );

    const priceMatch = xml.match(/<cbc:PriceAmount currencyID="COP">([^<]+)<\/cbc:PriceAmount>/);
    expect(priceMatch?.[1]).toBe('3333.333333');
    const qtyMatch = xml.match(
      /<cbc:InvoicedQuantity unitCode="KGM">([^<]+)<\/cbc:InvoicedQuantity>/
    );
    expect(qtyMatch?.[1]).toBe('300');
    expect(Math.abs(Number(qtyMatch![1]) * Number(priceMatch![1]) - 1000000)).toBeLessThan(0.01);

    // Un dígito real en el 6.º decimal (100.000001) no debe colapsar a 100.00
    const xmlSixthDecimal = buildColombiaUbl21DraftXml(
      {
        tenantId,
        source: 'sale',
        sourceId: 'sale-ubl-6th-dec',
        kind: 'DEE',
        environment: '2',
        issueDate: '2026-12-26',
        issueTime: '10:00:00-05:00',
        issuerNit: '900373115-3',
        issuerName: 'Quesería Demo',
        currencyCode: 'COP',
        localeCode: 'es-CO',
        resolution: {
          id: resolutionId,
          resolutionNumber: '18764000001234',
          prefix: 'SETP',
          technicalKey: 'tech-key-pound-test',
          consecutive: 990000102,
          documentNumber: 'SETP990000102',
        },
        buyer: {
          taxId: '222222222222',
          taxIdTypeCode: '13',
          name: 'Consumidor final',
          email: null,
          address: null,
          city: null,
          department: null,
          country: 'CO',
        },
        lines: [
          {
            lineNumber: 1,
            productName: 'Granel 6 decimales',
            productSku: 'GR6',
            unitMeasureCode: 'KGM',
            quantity: 1_000_000,
            unitPrice: 100.000001,
            discountAmount: 0,
            taxCategoryCode: '01',
            taxRate: 0,
            taxAmount: 0,
            lineTotal: 100_000_001,
          },
        ],
        subtotal: 100_000_001,
        ivaAmount: 0,
        incAmount: 0,
        icaAmount: 0,
        discountAmount: 0,
        totalAmount: 100_000_001,
      },
      'c'.repeat(96),
      { mode: 'dian' }
    );
    const sixthMatch = xmlSixthDecimal.match(
      /<cbc:PriceAmount currencyID="COP">([^<]+)<\/cbc:PriceAmount>/
    );
    expect(sixthMatch?.[1]).toBe('100.000001');
  });

  it('conserva el porcentaje exacto de descuento en recibo fiscal con unidad escalada (factor 700, 10 %)', async () => {
    const { resolveSaleReceiptTemplateContext } =
      await import('../services/receipt-renderer/sale-context.js');
    const { createReceiptTemplate } = await import('../services/receipt-templates.js');
    const caller = appRouter.createCaller(makeContext());
    const db = getDatabase();
    const now = new Date().toISOString();

    createReceiptTemplate(db, {
      tenantId,
      kind: 'fiscal_dee',
      name: 'Fiscal 80mm',
      layout: {
        paperWidth: '80mm',
        blocks: [
          { type: 'itemsTable', columns: ['name', 'qty', 'unitPrice', 'discount', 'total'] },
        ],
      },
      isActive: true,
      createdBy: userId,
    });

    const unit700kg = await caller.units.create({
      name: 'Estiba 700 kg',
      abbreviation: 'E700',
      dimension: 'mass',
      referenceFactor: 700_000,
    });
    const prodId = nanoid();
    db.insert(products)
      .values({
        id: prodId,
        tenantId,
        sku: `SKU-E700-${nanoid(6)}`,
        name: 'Azúcar 700 kg',
        price: 10,
        cost: 5,
        vatRateId: vat0Id,
        tracksStock: false,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(unitXProduct)
      .values({
        id: nanoid(),
        productId: prodId,
        unitId: unit700kg.id,
        equivalence: 1,
        price: 10,
        isBase: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();

    const created = await caller.sales.create({
      status: 'completed',
      items: [
        { productId: prodId, unitId: unit700kg.id, quantity: 1, unitPrice: 10, discount: 10 },
      ],
      payments: [{ method: 'cash', amount: 9 }],
    });
    const saleDetail = await caller.sales.getById({ id: created.id });
    const receipt = await resolveSaleReceiptTemplateContext({
      db,
      tenantId,
      fallbackSiteId: siteId,
      sale: saleDetail,
    });
    expect(receipt?.data.sale.items[0]?.discount).toBe(10);
  });

  it('ignora intentos rechazados y documentos no originarios al resolver unit_measure_code heredado', () => {
    const db = getDatabase();
    const saleId = nanoid();
    const prodId = nanoid();
    const lineId = nanoid();
    const t0 = '2026-12-20T10:00:00.000Z';
    const t1 = '2026-12-20T10:05:00.000Z';
    const t2 = '2026-12-20T10:10:00.000Z';

    const rejectedDocId = nanoid();
    const ncDocId = nanoid();
    const acceptedDocId = nanoid();

    db.insert(fiscalDocuments)
      .values([
        {
          id: rejectedDocId,
          tenantId,
          resolutionId,
          source: 'sale',
          sourceId: saleId,
          kind: 'DEE',
          providerId: 'colombia-mock',
          consecutive: 990000201,
          documentNumber: 'SETP990000201',
          cufe: 'cufe-rejected-legacy',
          status: 'rejected',
          buyerCountryCode: 'CO',
          buyerTaxId: '222222222222',
          buyerTaxIdTypeCode: '13',
          buyerName: 'Consumidor final',
          subtotal: 15000,
          taxAmount: 0,
          discountAmount: 0,
          totalAmount: 15000,
          currencyCode: 'COP',
          localeCode: 'es-CO',
          emittedByUserId: userId,
          emittedAt: t0,
        },
        {
          id: ncDocId,
          tenantId,
          resolutionId,
          source: 'sale',
          sourceId: saleId,
          kind: 'NC',
          providerId: 'colombia-mock',
          consecutive: 990000202,
          documentNumber: 'SETP990000202',
          cufe: 'cufe-nc-legacy',
          status: 'accepted',
          buyerCountryCode: 'CO',
          buyerTaxId: '222222222222',
          buyerTaxIdTypeCode: '13',
          buyerName: 'Consumidor final',
          subtotal: 15000,
          taxAmount: 0,
          discountAmount: 0,
          totalAmount: 15000,
          currencyCode: 'COP',
          localeCode: 'es-CO',
          emittedByUserId: userId,
          emittedAt: t1,
        },
        {
          id: acceptedDocId,
          tenantId,
          resolutionId,
          source: 'sale',
          sourceId: saleId,
          kind: 'DEE',
          providerId: 'colombia-mock',
          consecutive: 990000203,
          documentNumber: 'SETP990000203',
          cufe: 'cufe-accepted-legacy',
          status: 'accepted',
          buyerCountryCode: 'CO',
          buyerTaxId: '222222222222',
          buyerTaxIdTypeCode: '13',
          buyerName: 'Consumidor final',
          subtotal: 15000,
          taxAmount: 0,
          discountAmount: 0,
          totalAmount: 15000,
          currencyCode: 'COP',
          localeCode: 'es-CO',
          emittedByUserId: userId,
          emittedAt: t2,
        },
      ])
      .run();

    db.insert(fiscalDocumentItems)
      .values([
        {
          id: nanoid(),
          fiscalDocumentId: rejectedDocId,
          lineNumber: 1,
          productId: prodId,
          productName: 'Carne',
          productSku: 'SKU-1',
          unitMeasureCode: 'EA',
          quantity: 1,
          unitPrice: 15000,
          discountAmount: 0,
          taxRate: 0,
          taxAmount: 0,
          taxCategoryCode: '01',
          lineTotal: 15000,
        },
        {
          id: nanoid(),
          fiscalDocumentId: ncDocId,
          lineNumber: 1,
          productId: prodId,
          productName: 'Carne',
          productSku: 'SKU-1',
          unitMeasureCode: 'EA',
          quantity: 1,
          unitPrice: 15000,
          discountAmount: 0,
          taxRate: 0,
          taxAmount: 0,
          taxCategoryCode: '01',
          lineTotal: 15000,
        },
        {
          id: nanoid(),
          fiscalDocumentId: acceptedDocId,
          lineNumber: 1,
          productId: prodId,
          productName: 'Carne',
          productSku: 'SKU-1',
          unitMeasureCode: 'LBR',
          quantity: 1,
          unitPrice: 15000,
          discountAmount: 0,
          taxRate: 0,
          taxAmount: 0,
          taxCategoryCode: '01',
          lineTotal: 15000,
        },
      ])
      .run();

    const resolved = resolveLegacyFiscalUnitMeasureCodes(db, tenantId, saleId, [
      { id: lineId, productId: prodId, quantity: 1, unitPrice: 15000, total: 15000 },
    ]);
    expect(resolved.get(lineId)).toBe('LBR');
  });
});

describe('migración 0128 sobre base 0127 poblada (SQLite plano y SQLCipher)', () => {
  const dirs: string[] = [];

  afterAll(() => {
    closeDatabase();
    for (const dir of dirs) {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  for (const encrypted of [false, true]) {
    it(
      encrypted
        ? 'actualiza una base SQLCipher poblada de 0127 a 0128 preservando filas y CHECK'
        : 'actualiza una base SQLite plana poblada de 0127 a 0128 preservando filas y CHECK',
      async () => {
        const prefixDir = migrationsPrefix(127);
        const workdir = mkdtempSync(join(tmpdir(), 'puntovivo-mig-0128-'));
        dirs.push(prefixDir, workdir);
        const dbPath = join(workdir, encrypted ? 'cipher.db' : 'plain.db');
        const encryptionKey = encrypted ? '0123456789abcdef'.repeat(4) : undefined;

        closeDatabase();
        await initDatabase({ dbPath, encryptionKey, seedData: true, migrationsFolder: prefixDir });
        const raw = (getDatabase() as unknown as { $client: Database.Database }).$client;
        const tenant = raw.prepare('SELECT id FROM tenants LIMIT 1').get() as { id: string };
        const user = raw.prepare('SELECT id FROM users LIMIT 1').get() as { id: string };
        const site = raw.prepare('SELECT id FROM sites LIMIT 1').get() as { id: string };
        const vat = raw.prepare('SELECT id FROM vat_rates LIMIT 1').get() as { id: string };
        const unit = raw
          .prepare("SELECT id FROM units WHERE abbreviation = 'LB' LIMIT 1")
          .get() as {
          id: string;
        };

        raw.exec(`
          INSERT INTO products (id, tenant_id, sku, name, price, cost, vat_rate_id)
          VALUES ('p-mig-1', '${tenant.id}', 'SKU-MIG-1', 'Carne', 15000, 8000, '${vat.id}');
          INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name, opening_float, opening_count_denominations, expected_balance, status)
          VALUES ('cs-mig-1', '${tenant.id}', '${site.id}', '${user.id}', 'caja-mig', 0, '[]', 0, 'open');
          INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, subtotal, tax_amount, discount_amount, total, created_by)
          VALUES ('s-mig-1', '${tenant.id}', 'cs-mig-1', 'VTA-MIG-1', 'completed', 15000, 0, 0, 15000, '${user.id}');
          INSERT INTO sale_items (id, sale_id, product_id, quantity, unit_price, unit_id, unit_equivalence, unit_standard_code, total)
          VALUES ('si-mig-1', 's-mig-1', 'p-mig-1', 1, 15000, '${unit.id}', 1, 'LBR', 15000);
          INSERT INTO sale_returns (id, tenant_id, sale_id, subtotal, discount_amount, tax_amount, refund_amount, created_by)
          VALUES ('sr-mig-1', '${tenant.id}', 's-mig-1', 15000, 0, 0, 15000, '${user.id}');
          INSERT INTO sale_return_items (id, tenant_id, sale_return_id, sale_item_id, product_id, quantity, base_quantity, unit_price, unit_equivalence, unit_standard_code, total)
          VALUES ('sri-mig-1', '${tenant.id}', 'sr-mig-1', 'si-mig-1', 'p-mig-1', 1, 1, 15000, 1, 'LBR', 15000);
        `);
        closeDatabase();

        await initDatabase({
          dbPath,
          encryptionKey,
          seedData: false,
          migrationsFolder: MIGRATIONS,
        });
        const upgraded = (getDatabase() as unknown as { $client: Database.Database }).$client;

        const fkViolations = upgraded.prepare('PRAGMA foreign_key_check').all();
        expect(fkViolations).toEqual([]);

        const itemRow = upgraded
          .prepare('SELECT unit_standard_code, unit_fiscal_factor FROM sale_items WHERE id = ?')
          .get('si-mig-1') as { unit_standard_code: string; unit_fiscal_factor: number | null };
        expect(itemRow).toEqual({ unit_standard_code: 'LBR', unit_fiscal_factor: null });

        const retItemRow = upgraded
          .prepare(
            'SELECT unit_standard_code, unit_fiscal_factor FROM sale_return_items WHERE id = ?'
          )
          .get('sri-mig-1') as { unit_standard_code: string; unit_fiscal_factor: number | null };
        expect(retItemRow).toEqual({ unit_standard_code: 'LBR', unit_fiscal_factor: null });

        // El CHECK rechaza factor <= 0 y acepta NULL o positivo
        expect(() =>
          upgraded
            .prepare('UPDATE sale_items SET unit_fiscal_factor = 0 WHERE id = ?')
            .run('si-mig-1')
        ).toThrow(/CHECK constraint failed/i);
        expect(() =>
          upgraded
            .prepare('UPDATE sale_return_items SET unit_fiscal_factor = -0.5 WHERE id = ?')
            .run('sri-mig-1')
        ).toThrow(/CHECK constraint failed/i);
        upgraded
          .prepare('UPDATE sale_items SET unit_fiscal_factor = 0.5 WHERE id = ?')
          .run('si-mig-1');

        closeDatabase();
      },
      60_000
    );
  }
});
