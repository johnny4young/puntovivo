import { afterEach, describe, expect, it } from 'vitest';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { sites, tenants, unitXProduct, users } from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { registerDevice } from '../services/devices/devicesService.js';
import { parseColombiaSupplierXml } from '../services/fiscal/packs/co/supplier-xml-parser.js';
import { makeEnvelopeHeadersProxy } from './utils/criticalCommandFixture.js';

const SAMPLE_CUFE = 'a1'.repeat(48);
const SAMPLE_CUFE_2 = 'b2'.repeat(48);

function buildSampleInvoiceXml(opts: {
  cufe?: string;
  invoiceNumber?: string;
  supplierNit?: string;
  supplierName?: string;
  customerNit?: string;
  currency?: string;
  lines?: Array<{
    id: number;
    desc: string;
    sku?: string;
    qty: number;
    unitCode?: string;
    lineExt: number;
    ivaRate: number;
    ivaAmt: number;
  }>;
  wrapAttached?: boolean;
}) {
  const cufe = opts.cufe ?? SAMPLE_CUFE;
  const currency = opts.currency ?? 'COP';
  const lines = opts.lines ?? [
    {
      id: 1,
      desc: 'Harina de Trigo 50kg',
      sku: 'HAR-50',
      qty: 2,
      unitCode: 'KGM',
      lineExt: 200000,
      ivaRate: 19,
      ivaAmt: 38000,
    },
  ];
  const subtotal = lines.reduce((s, l) => s + l.lineExt, 0);
  const taxTotal = lines.reduce((s, l) => s + l.ivaAmt, 0);
  const total = subtotal + taxTotal;
  const lineXml = lines
    .map(
      l => `
    <cac:InvoiceLine>
      <cbc:ID>${l.id}</cbc:ID>
      <cbc:InvoicedQuantity unitCode="${l.unitCode ?? 'EA'}">${l.qty}</cbc:InvoicedQuantity>
      <cbc:LineExtensionAmount currencyID="${currency}">${l.lineExt.toFixed(2)}</cbc:LineExtensionAmount>
      <cac:TaxTotal>
        <cbc:TaxAmount currencyID="${currency}">${l.ivaAmt.toFixed(2)}</cbc:TaxAmount>
        <cac:TaxSubtotal>
          <cbc:TaxableAmount currencyID="${currency}">${l.lineExt.toFixed(2)}</cbc:TaxableAmount>
          <cbc:TaxAmount currencyID="${currency}">${l.ivaAmt.toFixed(2)}</cbc:TaxAmount>
          <cac:TaxCategory>
            <cbc:Percent>${l.ivaRate.toFixed(2)}</cbc:Percent>
            <cac:TaxScheme><cbc:ID>01</cbc:ID><cbc:Name>IVA</cbc:Name></cac:TaxScheme>
          </cac:TaxCategory>
        </cac:TaxSubtotal>
      </cac:TaxTotal>
      <cac:Item>
        <cbc:Description>${l.desc}</cbc:Description>
        ${l.sku ? `<cac:SellersItemIdentification><cbc:ID>${l.sku}</cbc:ID></cac:SellersItemIdentification>` : ''}
      </cac:Item>
      <cac:Price><cbc:PriceAmount currencyID="${currency}">${(l.lineExt / l.qty).toFixed(2)}</cbc:PriceAmount></cac:Price>
    </cac:InvoiceLine>`
    )
    .join('');

  const invoice = `<?xml version="1.0" encoding="UTF-8"?>
<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2"
  xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2"
  xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
  <cbc:ID>${opts.invoiceNumber ?? 'FEV-9001'}</cbc:ID>
  <cbc:UUID schemeName="CUFE-SHA384">${cufe}</cbc:UUID>
  <cbc:IssueDate>2026-11-26</cbc:IssueDate>
  <cbc:DocumentCurrencyCode>${currency}</cbc:DocumentCurrencyCode>
  <cac:AccountingSupplierParty>
    <cac:Party>
      <cac:PartyTaxScheme>
        <cbc:RegistrationName>${opts.supplierName ?? 'Molinos del Sur S.A.S.'}</cbc:RegistrationName>
        <cbc:CompanyID schemeID="7" schemeName="31">${opts.supplierNit ?? '900123456'}</cbc:CompanyID>
      </cac:PartyTaxScheme>
    </cac:Party>
  </cac:AccountingSupplierParty>
  <cac:AccountingCustomerParty>
    <cac:Party>
      <cac:PartyTaxScheme>
        <cbc:RegistrationName>Mi Tienda S.A.S.</cbc:RegistrationName>
        <cbc:CompanyID schemeID="3" schemeName="31">${opts.customerNit ?? '900373115'}</cbc:CompanyID>
      </cac:PartyTaxScheme>
    </cac:Party>
  </cac:AccountingCustomerParty>
  <cac:TaxTotal>
    <cbc:TaxAmount currencyID="${currency}">${taxTotal.toFixed(2)}</cbc:TaxAmount>
  </cac:TaxTotal>
  <cac:LegalMonetaryTotal>
    <cbc:LineExtensionAmount currencyID="${currency}">${subtotal.toFixed(2)}</cbc:LineExtensionAmount>
    <cbc:TaxExclusiveAmount currencyID="${currency}">${subtotal.toFixed(2)}</cbc:TaxExclusiveAmount>
    <cbc:TaxInclusiveAmount currencyID="${currency}">${total.toFixed(2)}</cbc:TaxInclusiveAmount>
    <cbc:PayableAmount currencyID="${currency}">${total.toFixed(2)}</cbc:PayableAmount>
  </cac:LegalMonetaryTotal>
  ${lineXml}
</Invoice>`;

  if (!opts.wrapAttached) return invoice;
  return `<?xml version="1.0" encoding="UTF-8"?>
<AttachedDocument xmlns="urn:oasis:names:specification:ubl:schema:xsd:AttachedDocument-2"
  xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2"
  xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
  <cac:Attachment>
    <cac:ExternalReference>
      <cbc:Description><![CDATA[${invoice}]]></cbc:Description>
    </cac:ExternalReference>
  </cac:Attachment>
</AttachedDocument>`;
}

async function buildAdminCaller(server: PuntovivoServer) {
  const db = getDatabase();
  const tenant = db.select().from(tenants).limit(1).get()!;
  const user = db.select().from(users).limit(1).get()!;
  const site = db.select().from(sites).limit(1).get()!;
  const device = await registerDevice(db, {
    tenantId: tenant.id,
    userId: user.id,
    kind: 'web',
    name: 'XML Test Register',
  });
  const ctx: Context = {
    req: {
      server: server.app,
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
  return { db, ctx, caller: appRouter.createCaller(ctx), tenantId: tenant.id, siteId: site.id };
}

describe('Recepción de XML de proveedores (parseSupplierXml y persistencia en compras)', () => {
  let server: PuntovivoServer | null = null;

  afterEach(async () => {
    if (server) {
      await server.close();
      server = null;
    }
  });

  it('parsea AttachedDocument (CDATA) e Invoice independiente de 1 y varias líneas con costo unitario neto', () => {
    const single = parseColombiaSupplierXml(buildSampleInvoiceXml({ wrapAttached: true }));
    expect(single.cufe).toBe(SAMPLE_CUFE);
    expect(single.invoiceNumber).toBe('FEV-9001');
    expect(single.supplier.taxId).toBe('900123456');
    expect(single.lines).toHaveLength(1);
    expect(single.lines[0]!.netUnitPrice).toBe(100000);
    expect(single.lines[0]!.taxAmount).toBe(38000);
    expect(single.subtotal).toBe(200000);
    expect(single.taxAmount).toBe(38000);
    expect(single.total).toBe(238000);

    const multi = parseColombiaSupplierXml(
      buildSampleInvoiceXml({
        cufe: SAMPLE_CUFE_2,
        currency: 'USD',
        lines: [
          { id: 1, desc: 'Item A', qty: 4, lineExt: 40000, ivaRate: 19, ivaAmt: 7600 },
          { id: 2, desc: 'Item B', qty: 2, lineExt: 30000, ivaRate: 0, ivaAmt: 0 },
        ],
      })
    );
    expect(multi.lines).toHaveLength(2);
    expect(multi.currency).toBe('USD');
    expect(multi.currencyMismatch).toBe(true);
    expect(multi.lines[0]!.netUnitPrice).toBe(10000);
    expect(multi.lines[1]!.netUnitPrice).toBe(15000);
  });

  it('rechaza XXE (DOCTYPE/ENTITY en XML externo y en CDATA) y archivos > 2 MiB', () => {
    const outerXxe = `<?xml version="1.0"?><!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><Invoice/>`;
    expect(() => parseColombiaSupplierXml(outerXxe)).toThrow();

    const cdataXxe = `<AttachedDocument><cac:Attachment><cac:ExternalReference><cbc:Description><![CDATA[<!DOCTYPE x><Invoice/>]]></cbc:Description></cac:ExternalReference></cac:Attachment></AttachedDocument>`;
    expect(() => parseColombiaSupplierXml(cdataXxe)).toThrow();

    const oversized = '<Invoice>' + 'a'.repeat(2 * 1024 * 1024 + 64) + '</Invoice>';
    expect(() => parseColombiaSupplierXml(oversized)).toThrow();
  });

  it('guarda XML y CUFE derivado en servidor, bloquea duplicados activos, permite reimportar tras anular y sirve getSupplierXml', async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const { caller } = await buildAdminCaller(server);

    const provider = await caller.providers.create({
      name: 'Molinos del Sur S.A.S.',
      taxId: '900.123.456-8',
      taxIdTypeCode: '31',
      isElectronicInvoicer: true,
    });
    expect(provider.taxId).toBe('900123456');
    expect(provider.taxIdCheckDigit).toBe('8');

    const unitsList = await caller.units.list({ page: 1, perPage: 20 });
    const unitId = unitsList.items[0]!.id;
    const product = await caller.products.create({
      name: 'Harina de Trigo 50kg',
      sku: 'HAR-50',
      price: 120000,
      cost: 100000,
    });

    const xml = buildSampleInvoiceXml({ wrapAttached: true });
    const preview = await caller.purchases.parseSupplierXml({ xml });
    expect(preview.matchedProvider?.id).toBe(provider.id);
    expect(preview.lines[0]!.matchedProduct?.id).toBe(product.id);
    expect(preview.isDuplicateCufe).toBe(false);

    const created = await caller.purchases.create({
      providerId: provider.id,
      documentType: 'invoice',
      documentNumber: preview.invoiceNumber,
      supplierXml: xml,
      items: [
        {
          productId: product.id,
          unitId,
          quantity: 2,
          costPerUnit: preview.lines[0]!.netUnitPrice,
        },
      ],
    });
    expect(created.fiscalSummary.supplierCufe).toBe(SAMPLE_CUFE);
    expect(created.fiscalSummary.hasSupplierXml).toBe(true);

    const fetchedXml = await caller.purchases.getSupplierXml({ purchaseId: created.id });
    expect(fetchedXml.cufe).toBe(SAMPLE_CUFE);
    expect(fetchedXml.xml).toContain('FEV-9001');

    // Duplicado activo debe rechazarse con PURCHASE_SUPPLIER_CUFE_DUPLICATE
    await expect(
      caller.purchases.create({
        providerId: provider.id,
        supplierXml: xml,
        items: [{ productId: product.id, unitId, quantity: 1, costPerUnit: 100000 }],
      })
    ).rejects.toThrow(/already exists/i);

    // Tras anular la compra, se puede volver a importar el mismo XML/CUFE
    await caller.purchases.void({ id: created.id, reason: 'Error de cantidades' });
    const reimported = await caller.purchases.create({
      providerId: provider.id,
      supplierXml: xml,
      items: [{ productId: product.id, unitId, quantity: 2, costPerUnit: 100000 }],
    });
    expect(reimported.fiscalSummary.supplierCufe).toBe(SAMPLE_CUFE);
  });

  it('decodifica entidades XML estándar, AttachedDocument escapado con entidades y rechaza montos negativos', () => {
    const withEntities = buildSampleInvoiceXml({
      supplierName: 'ACME &amp; CIA &quot;Norte&quot;',
      lines: [
        {
          id: 1,
          desc: 'Caf&#233; &amp; Az&#xfa;car',
          sku: 'CAF-1',
          qty: 2,
          lineExt: 50000,
          ivaRate: 19,
          ivaAmt: 9500,
        },
      ],
    });
    const parsedStandalone = parseColombiaSupplierXml(withEntities);
    expect(parsedStandalone.supplier.name).toBe('ACME & CIA "Norte"');
    expect(parsedStandalone.lines[0]!.description).toBe('Café & Azúcar');

    // AttachedDocument con el Invoice escapado con entidades (&lt;Invoice...&gt;) en vez de CDATA
    const escapedInvoice = withEntities
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;');
    const entityAttached = `<?xml version="1.0" encoding="UTF-8"?>
<AttachedDocument xmlns="urn:oasis:names:specification:ubl:schema:xsd:AttachedDocument-2"
  xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2"
  xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
  <cac:Attachment>
    <cac:ExternalReference>
      <cbc:Description>${escapedInvoice}</cbc:Description>
    </cac:ExternalReference>
  </cac:Attachment>
</AttachedDocument>`;
    const parsedAttached = parseColombiaSupplierXml(entityAttached);
    expect(parsedAttached.cufe).toBe(SAMPLE_CUFE);
    expect(parsedAttached.supplier.name).toBe('ACME & CIA "Norte"');
    expect(parsedAttached.lines[0]!.description).toBe('Café & Azúcar');

    // AttachedDocument con DOCTYPE escapado con entidades debe seguir siendo rechazado
    const escapedXxe = `<AttachedDocument><cac:Attachment><cac:ExternalReference><cbc:Description>&lt;!DOCTYPE foo&gt;&lt;Invoice/&gt;</cbc:Description></cac:ExternalReference></cac:Attachment></AttachedDocument>`;
    expect(() => parseColombiaSupplierXml(escapedXxe)).toThrow();

    // Montos monetarios negativos deben rechazarse
    const negativeLine = buildSampleInvoiceXml({
      lines: [{ id: 1, desc: 'Item', qty: 1, lineExt: -10000, ivaRate: 0, ivaAmt: 0 }],
    });
    expect(() => parseColombiaSupplierXml(negativeLine)).toThrow();

    const negativeTax = buildSampleInvoiceXml({
      lines: [{ id: 1, desc: 'Item', qty: 1, lineExt: 10000, ivaRate: 19, ivaAmt: -1900 }],
    });
    expect(() => parseColombiaSupplierXml(negativeTax)).toThrow();

    const negativePayable = buildSampleInvoiceXml({}).replace(
      '<cbc:PayableAmount currencyID="COP">238000.00</cbc:PayableAmount>',
      '<cbc:PayableAmount currencyID="COP">-238000.00</cbc:PayableAmount>'
    );
    expect(() => parseColombiaSupplierXml(negativePayable)).toThrow();
  });

  it('ignora servicios sin inventario, resuelve solo unidades asignadas al producto y expone lotes, series y equivalencia', async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const { db, caller } = await buildAdminCaller(server);

    const provider = await caller.providers.create({
      name: 'ACME & CIA',
      taxId: '900888777-1',
      taxIdTypeCode: '31',
      isElectronicInvoicer: true,
    });

    const unitsList = await caller.units.list({ page: 1, perPage: 20 });
    const baseUnit = unitsList.items[0]!;
    const kgUnit = await caller.units.create({
      name: 'Kilogramo Extra',
      abbreviation: 'KGX',
      standardCode: 'KGM',
    });
    const boxUnit = await caller.units.create({
      name: 'Caja x12',
      abbreviation: 'BX12',
      standardCode: 'BX',
    });

    // Servicio sin control de inventario (tracksStock = false)
    await caller.products.create({
      name: 'Servicio de Transporte',
      sku: 'SRV-1',
      price: 50000,
      cost: 40000,
      tracksStock: false,
    });

    // Producto normal con unidad base distinta a KGM (no tiene kgUnit asignada)
    const normalProduct = await caller.products.create({
      name: 'Arroz Blanco',
      sku: 'ARR-1',
      price: 5000,
      cost: 3000,
    });

    // Producto con lotes y unidad secundaria Caja x12 (equivalencia 12)
    const lotProduct = await caller.products.create({
      name: 'Leche UHT',
      sku: 'LEC-1',
      price: 4500,
      cost: 3200,
      tracksLots: true,
    });
    db.insert(unitXProduct)
      .values({
        id: 'uxp-lot-box-12',
        productId: lotProduct.id,
        unitId: boxUnit.id,
        equivalence: 12,
        price: 50000,
        isBase: false,
      })
      .run();

    const xml = buildSampleInvoiceXml({
      supplierName: 'ACME &amp; CIA',
      supplierNit: '900888777',
      lines: [
        {
          id: 1,
          desc: 'Servicio de Transporte',
          sku: 'SRV-1',
          qty: 1,
          unitCode: 'EA',
          lineExt: 40000,
          ivaRate: 0,
          ivaAmt: 0,
        },
        {
          id: 2,
          desc: 'Arroz Blanco',
          sku: 'ARR-1',
          qty: 5,
          unitCode: 'KGM', // existe en tenant pero NO está asignada a normalProduct
          lineExt: 15000,
          ivaRate: 0,
          ivaAmt: 0,
        },
        {
          id: 3,
          desc: 'Leche UHT',
          sku: 'LEC-1',
          qty: 2,
          unitCode: 'BX',
          lineExt: 72000,
          ivaRate: 0,
          ivaAmt: 0,
        },
      ],
    });

    const preview = await caller.purchases.parseSupplierXml({ xml });
    expect(preview.matchedProvider?.id).toBe(provider.id);

    // Línea 1: servicio no se asocia
    expect(preview.lines[0]!.matchedProduct).toBeNull();

    // Línea 2: producto normal cae a su unidad asignada (baseUnit), NO a kgUnit
    expect(preview.lines[1]!.matchedProduct?.id).toBe(normalProduct.id);
    expect(preview.lines[1]!.matchedUnit?.id).toBe(baseUnit.id);
    expect(preview.lines[1]!.matchedUnit?.id).not.toBe(kgUnit.id);

    // Línea 3: producto con lotes resuelve Caja x12 con equivalencia 12 y banderas de trazabilidad
    expect(preview.lines[2]!.matchedProduct).toMatchObject({
      id: lotProduct.id,
      tracksLots: true,
      tracksSerials: false,
    });
    expect(preview.lines[2]!.matchedUnit).toMatchObject({
      id: boxUnit.id,
      equivalence: 12,
    });

    // Confirmar que purchases.create acepta las líneas resueltas con totales exactos
    const created = await caller.purchases.create({
      providerId: provider.id,
      supplierXml: xml,
      items: [
        {
          productId: preview.lines[1]!.matchedProduct!.id,
          unitId: preview.lines[1]!.matchedUnit!.id,
          quantity: preview.lines[1]!.quantity,
          costPerUnit: preview.lines[1]!.netUnitPrice,
        },
        {
          productId: preview.lines[2]!.matchedProduct!.id,
          unitId: preview.lines[2]!.matchedUnit!.id,
          quantity: preview.lines[2]!.quantity,
          costPerUnit: preview.lines[2]!.netUnitPrice,
          lotReceipts: [{ lotNumber: 'LOT-XML-1', baseQuantity: 24 }],
        },
      ],
    });
    expect(created.total).toBe(87000);
  });
});
