/**
 * Site boundary of a paired terminal for procedures whose input names no site.
 *
 * The tenant middleware compares an explicit `siteId`. A procedure that only
 * takes a record id, or leaves its site filter optional, declares itself here.
 */
import { and, eq } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  cashSessions,
  inventoryCountSessions,
  inventoryMovements,
  inventoryTransformations,
  orders,
  purchases,
  registerIncidents,
  restaurantChecks,
  restaurantServices,
  restaurantTables,
  sales,
  sequentials,
  sitePeripherals,
} from '../../db/schema.js';

type RecordSiteLookup = (
  db: DatabaseInstance,
  tenantId: string,
  recordId: string
) => string | null | undefined;

const SITE_OWNED_TABLES = {
  inventoryCountSessions,
  inventoryMovements,
  inventoryTransformations,
  orders,
  purchases,
  registerIncidents,
  restaurantTables,
  sequentials,
  sitePeripherals,
} as const;

function siteOf(name: keyof typeof SITE_OWNED_TABLES): RecordSiteLookup {
  const table = SITE_OWNED_TABLES[name];
  return (db, tenantId, recordId) =>
    db
      .select({ siteId: table.siteId })
      .from(table)
      .where(and(eq(table.id, recordId), eq(table.tenantId, tenantId)))
      .get()?.siteId;
}

/** Drawer, else open restaurant service. A retail draft has neither and belongs to no site. */
const siteOfSale: RecordSiteLookup = (db, tenantId, saleId) => {
  const row = db
    .select({ drawerSiteId: cashSessions.siteId, serviceSiteId: restaurantServices.siteId })
    .from(sales)
    .leftJoin(
      cashSessions,
      and(eq(cashSessions.id, sales.cashSessionId), eq(cashSessions.tenantId, tenantId))
    )
    .leftJoin(
      restaurantChecks,
      and(eq(restaurantChecks.saleId, sales.id), eq(restaurantChecks.tenantId, tenantId))
    )
    .leftJoin(
      restaurantServices,
      and(
        eq(restaurantServices.id, restaurantChecks.serviceId),
        eq(restaurantServices.tenantId, tenantId)
      )
    )
    .where(and(eq(sales.id, saleId), eq(sales.tenantId, tenantId)))
    .get();
  return row?.drawerSiteId ?? row?.serviceSiteId;
};

const RECORD_SITE_GUARDS: Readonly<
  Record<string, readonly [inputKey: string, lookup: RecordSiteLookup]>
> = {
  'sales.getById': ['id', siteOfSale],
  'sales.previewReturn': ['id', siteOfSale],
  'sales.update': ['id', siteOfSale],
  'sales.returnSale': ['id', siteOfSale],
  'sales.void': ['id', siteOfSale],
  'sales.completeDraft': ['saleId', siteOfSale],
  'sales.getForReprint': ['saleId', siteOfSale],
  'sales.suspend': ['saleId', siteOfSale],
  'sales.resume': ['saleId', siteOfSale],
  'sales.discardDraft': ['saleId', siteOfSale],
  'sales.carryOver': ['saleId', siteOfSale],
  'sales.changeTable': ['saleId', siteOfSale],
  'sales.splitDraft': ['sourceSaleId', siteOfSale],
  'peripherals.renderReceiptHtml': ['saleId', siteOfSale],
  'peripherals.renderReceiptShare': ['saleId', siteOfSale],
  'peripherals.buildReceiptBytes': ['saleId', siteOfSale],
  'peripherals.printReceipt': ['saleId', siteOfSale],
  'peripherals.update': ['id', siteOf('sitePeripherals')],
  'peripherals.setActive': ['id', siteOf('sitePeripherals')],
  'peripherals.test': ['id', siteOf('sitePeripherals')],
  'peripherals.remove': ['id', siteOf('sitePeripherals')],
  'purchases.getById': ['id', siteOf('purchases')],
  'purchases.getDocument': ['purchaseId', siteOf('purchases')],
  'purchases.setDocument': ['purchaseId', siteOf('purchases')],
  'purchases.attachDocument': ['purchaseId', siteOf('purchases')],
  'purchases.createFromOrder': ['orderId', siteOf('orders')],
  'purchases.returnPurchase': ['id', siteOf('purchases')],
  'purchases.void': ['id', siteOf('purchases')],
  'orders.getById': ['id', siteOf('orders')],
  'orders.void': ['id', siteOf('orders')],
  'orders.submitDraft': ['id', siteOf('orders')],
  'inventory.getMovement': ['id', siteOf('inventoryMovements')],
  'inventory.getCountSession': ['id', siteOf('inventoryCountSessions')],
  'inventory.saveCountSession': ['id', siteOf('inventoryCountSessions')],
  'inventory.submitCountSession': ['id', siteOf('inventoryCountSessions')],
  'inventory.approveCountSession': ['id', siteOf('inventoryCountSessions')],
  'inventory.rejectCountSession': ['id', siteOf('inventoryCountSessions')],
  'inventoryTransformations.getById': ['id', siteOf('inventoryTransformations')],
  'inventoryTransformations.void': ['id', siteOf('inventoryTransformations')],
  'restaurantTables.getById': ['id', siteOf('restaurantTables')],
  'restaurantTables.update': ['id', siteOf('restaurantTables')],
  'restaurantTables.archive': ['id', siteOf('restaurantTables')],
  'registerIncidents.resolve': ['id', siteOf('registerIncidents')],
  'sequentials.delete': ['id', siteOf('sequentials')],
};

/** Reads whose omitted `siteId` means "every site"; a paired terminal means its own. */
const OPTIONAL_SITE_FILTERS: ReadonlySet<string> = new Set([
  'fiscalNumbering.list',
  'fiscalNumbering.usage',
  'inventory.listCountSessions',
  'inventory.listMovements',
  'inventoryLots.activeSuggestions',
  'inventoryLots.expiring',
  'inventoryTransformations.list',
  'kds.list',
  'managerApprovals.queue',
  'payments.pendingTransfers',
  'payments.transferReconciliation',
  'registerIncidents.listOpen',
  'sequentials.list',
]);

/** Every procedure this module confines, so a test can check each one still exists. */
export const PAIRED_SITE_PROCEDURES: readonly string[] = [
  ...Object.keys(RECORD_SITE_GUARDS),
  ...OPTIONAL_SITE_FILTERS,
];

/** Site that owns the record the input names, or undefined when nothing has to be compared. */
export function resolveInputRecordSite(
  db: DatabaseInstance,
  tenantId: string,
  path: string,
  input: Record<string, unknown>
): string | null | undefined {
  const guard = RECORD_SITE_GUARDS[path];
  if (!guard) return undefined;
  const recordId = input[guard[0]];
  return typeof recordId === 'string' ? guard[1](db, tenantId, recordId) : undefined;
}

/** Input with the paired site filled in, or null when the procedure needs no filter. */
export function withPairedSiteFilter(
  path: string,
  rawInput: unknown,
  pairedSiteId: string
): Record<string, unknown> | null {
  if (!OPTIONAL_SITE_FILTERS.has(path)) return null;
  const record = (rawInput ?? {}) as Record<string, unknown>;
  return record.siteId ? null : { ...record, siteId: pairedSiteId };
}
