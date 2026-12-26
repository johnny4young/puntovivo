/**
 * Site boundary of a paired terminal for procedures whose input names no site.
 *
 * The tenant middleware compares an explicit `siteId`. A procedure that only
 * takes a record id, or leaves its site filter optional, declares itself here.
 */
import { and, eq } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  cashSessionHandoffs,
  cashSessions,
  employeeSchedulePlans,
  employeeShifts,
  fiscalNumberingResolutions,
  hardwareOutbox,
  inventoryCountSessions,
  inventoryLots,
  inventoryMovements,
  inventoryTransformationRecipes,
  inventoryTransformations,
  kdsOrders,
  managerApprovalRequests,
  orders,
  paymentOutbox,
  pharmacyFneAuthorizations,
  pharmacyProfessionalAuthorizations,
  priceSuggestions,
  productSerials,
  promotions,
  purchases,
  registerIncidents,
  restaurantChecks,
  restaurantServices,
  restaurantTables,
  sales,
  scheduledShifts,
  sequentials,
  sitePeripherals,
} from '../../db/schema.js';

type RecordSiteLookup = (
  db: DatabaseInstance,
  tenantId: string,
  recordId: string
) => string | null | undefined;

const SITE_OWNED_TABLES = {
  cashSessionHandoffs,
  cashSessions,
  employeeSchedulePlans,
  employeeShifts,
  fiscalNumberingResolutions,
  inventoryCountSessions,
  inventoryLots,
  inventoryMovements,
  inventoryTransformationRecipes,
  inventoryTransformations,
  kdsOrders,
  managerApprovalRequests,
  orders,
  pharmacyFneAuthorizations,
  pharmacyProfessionalAuthorizations,
  priceSuggestions,
  promotions,
  purchases,
  registerIncidents,
  restaurantTables,
  scheduledShifts,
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
export const siteOfSale: RecordSiteLookup = (db, tenantId, saleId) => {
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

/** Register charges and QR presentations keep their site in the payload. */
const siteOfPayment: RecordSiteLookup = (db, tenantId, outboxId) => {
  const siteId = db
    .select({ payload: paymentOutbox.payload })
    .from(paymentOutbox)
    .where(and(eq(paymentOutbox.id, outboxId), eq(paymentOutbox.tenantId, tenantId)))
    .get()?.payload.siteId;
  return typeof siteId === 'string' ? siteId : undefined;
};

const siteOfHardwareJob: RecordSiteLookup = (db, tenantId, jobId) =>
  db
    .select({ siteId: sitePeripherals.siteId })
    .from(hardwareOutbox)
    .innerJoin(
      sitePeripherals,
      and(
        eq(sitePeripherals.id, hardwareOutbox.peripheralId),
        eq(sitePeripherals.tenantId, tenantId)
      )
    )
    .where(and(eq(hardwareOutbox.id, jobId), eq(hardwareOutbox.tenantId, tenantId)))
    .get()?.siteId;

const siteOfProductSerial: RecordSiteLookup = (db, tenantId, serialId) =>
  db
    .select({ siteId: productSerials.currentSiteId })
    .from(productSerials)
    .where(and(eq(productSerials.id, serialId), eq(productSerials.tenantId, tenantId)))
    .get()?.siteId ?? null;

const RECORD_SITE_GUARDS: ReadonlyArray<
  readonly [lookup: RecordSiteLookup, inputKey: string, paths: readonly string[]]
> = [
  [
    siteOfSale,
    'id',
    ['sales.getById', 'sales.previewReturn', 'sales.update', 'sales.returnSale', 'sales.void'],
  ],
  [
    siteOfSale,
    'saleId',
    [
      'sales.completeDraft',
      'sales.getForReprint',
      'sales.suspend',
      'sales.resume',
      'sales.discardDraft',
      'sales.carryOver',
      'sales.changeTable',
      'sales.quotePromotions',
      'lossPrevention.evaluateCheckout',
      'lossPrevention.evaluateShiftAction',
      'peripherals.renderReceiptHtml',
      'peripherals.renderReceiptShare',
      'peripherals.buildReceiptBytes',
      'peripherals.printReceipt',
    ],
  ],
  [siteOfSale, 'sourceSaleId', ['sales.splitDraft']],
  [siteOfPayment, 'chargeId', ['payments.walletChargeStatus', 'payments.cancelWalletCharge']],
  [siteOfPayment, 'presentationId', ['payments.presentation', 'payments.closePresentation']],
  [siteOfPayment, 'outboxId', ['payments.retryOutbox', 'payments.markSettled']],
  [siteOfHardwareJob, 'id', ['peripherals.retryHardwareOutbox']],
  [
    siteOf('cashSessions'),
    'sessionId',
    [
      'cashSessions.dayCloseSummary',
      'cashSessions.movements',
      'cashSessions.pendingChecks',
      'cashSessions.explainDifference',
      'cashSessions.submitCashierClosingNote',
    ],
  ],
  [siteOf('cashSessionHandoffs'), 'handoffId', ['cashSessions.receiveHandoff']],
  [
    siteOf('sitePeripherals'),
    'id',
    ['peripherals.update', 'peripherals.setActive', 'peripherals.test', 'peripherals.remove'],
  ],
  [siteOf('purchases'), 'id', ['purchases.getById', 'purchases.returnPurchase', 'purchases.void']],
  [
    siteOf('purchases'),
    'purchaseId',
    [
      'purchases.getDocument',
      'purchases.setDocument',
      'purchases.attachDocument',
      'providerPayables.createInvoice',
    ],
  ],
  [siteOf('orders'), 'id', ['orders.getById', 'orders.void', 'orders.submitDraft']],
  [siteOf('orders'), 'orderId', ['purchases.createFromOrder']],
  [siteOf('inventoryMovements'), 'id', ['inventory.getMovement']],
  [siteOf('inventoryMovements'), 'movementId', ['inventory.resolveMovementSource']],
  [
    siteOf('inventoryCountSessions'),
    'id',
    [
      'inventory.getCountSession',
      'inventory.saveCountSession',
      'inventory.submitCountSession',
      'inventory.approveCountSession',
      'inventory.rejectCountSession',
    ],
  ],
  [
    siteOf('inventoryTransformations'),
    'id',
    ['inventoryTransformations.getById', 'inventoryTransformations.void'],
  ],
  [siteOf('inventoryTransformationRecipes'), 'id', ['inventoryTransformations.getRecipe']],
  [
    siteOf('inventoryLots'),
    'lotId',
    [
      'inventoryLots.adjustUntouchedUnitCost',
      'inventoryLots.suggestDiscount',
      'pharmacy.transitionLot',
      'pharmacy.destroyLot',
      'pharmacy.createRecall',
    ],
  ],
  [siteOf('inventoryLots'), 'sourceLotId', ['pharmacy.fractionateLot']],
  [siteOfProductSerial, 'serialId', ['productSerials.markDefective']],
  [
    siteOf('priceSuggestions'),
    'suggestionId',
    ['inventoryLots.dismissSuggestion', 'promotions.activateExpirySuggestion'],
  ],
  [siteOf('promotions'), 'id', ['promotions.update', 'promotions.transition']],
  [siteOf('pharmacyProfessionalAuthorizations'), 'id', ['pharmacy.revokeAuthorization']],
  [siteOf('pharmacyFneAuthorizations'), 'id', ['pharmacy.revokeFneAuthorization']],
  [siteOf('kdsOrders'), 'id', ['kds.markReady', 'kds.recall', 'kds.resend']],
  [siteOf('kdsOrders'), 'orderId', ['kds.transitionLine']],
  [
    siteOf('restaurantTables'),
    'id',
    ['restaurantTables.getById', 'restaurantTables.update', 'restaurantTables.archive'],
  ],
  [
    siteOf('restaurantTables'),
    'tableId',
    [
      'restaurantServices.openCheck',
      'restaurantServices.addRound',
      'restaurantServices.getPrecheck',
      'restaurantServices.printPrecheck',
      'restaurantServices.splitEqual',
      'restaurantServices.splitSharedLine',
      'restaurantServices.regroupChecks',
      'restaurantServices.setBillRequested',
      'restaurantServices.setPendingRound',
      'restaurantServices.getTableState',
      'sales.create',
    ],
  ],
  [
    siteOf('scheduledShifts'),
    'id',
    ['employeeShifts.schedule.update', 'employeeShifts.schedule.cancel'],
  ],
  [
    siteOf('scheduledShifts'),
    'scheduledShiftId',
    [
      'employeeShifts.attendance.planActual.candidates',
      'employeeShifts.attendance.planActual.record',
    ],
  ],
  [
    siteOf('employeeShifts'),
    'employeeShiftId',
    ['employeeShifts.attendance.corrections.list', 'employeeShifts.attendance.corrections.create'],
  ],
  [
    siteOf('employeeSchedulePlans'),
    'id',
    [
      'workforce.schedulePlans.get',
      'workforce.schedulePlans.regenerate',
      'workforce.schedulePlans.discard',
      'workforce.schedulePlans.publish',
    ],
  ],
  [
    siteOf('fiscalNumberingResolutions'),
    'id',
    ['fiscalNumbering.activate', 'fiscalNumbering.retire', 'fiscalNumbering.remove'],
  ],
  [siteOf('registerIncidents'), 'id', ['registerIncidents.resolve']],
  [siteOf('sequentials'), 'id', ['sequentials.delete']],
  [
    siteOf('managerApprovalRequests'),
    'requestId',
    ['managerApprovals.decideWithPin', 'managerApprovals.cancel'],
  ],
];

const GUARD_BY_PATH = new Map(
  RECORD_SITE_GUARDS.flatMap(([lookup, inputKey, paths]) =>
    paths.map(path => [path, { lookup, inputKey }] as const)
  )
);

/** Reads whose omitted `siteId` means "every site"; a paired terminal means its own. */
const OPTIONAL_SITE_FILTERS: ReadonlySet<string> = new Set([
  'employeeShifts.attendance.costs',
  'employeeShifts.attendance.export',
  'employeeShifts.attendance.list',
  'employeeShifts.attendance.planActual.list',
  'employeeShifts.schedule.list',
  'fiscalNumbering.list',
  'fiscalNumbering.usage',
  'inventory.listCountSessions',
  'inventory.listMovements',
  'inventoryLots.activeSuggestions',
  'inventoryLots.expiring',
  'inventoryTransformations.list',
  'inventoryTransformations.listRecipes',
  'kds.list',
  'managerApprovals.queue',
  'payments.pendingTransfers',
  'payments.transferReconciliation',
  'pharmacy.listAuthorizations',
  'pharmacy.listFneAuthorizations',
  'pharmacy.listFractionations',
  'registerIncidents.listOpen',
  'sales.listDrafts',
  'sequentials.list',
  'workforce.assignments',
  'workforce.contracts.list',
  'workforce.timeOff.list',
]);

/** Figures of the whole business with no site to narrow them to. */
const BUSINESS_WIDE_PROCEDURES: readonly string[] = [
  'companion.snapshot',
  'operations.morningRecap',
  'payments.listProposals',
  'payments.methodBreakdown',
  'payments.peekOutbox',
  'payments.reconciliation',
  'payments.reviewProposal',
];

const BUSINESS_WIDE_ROUTERS = ['events.', 'sync.', 'workforce.payroll.'];

/** What a till still needs from those routers; none returns the records of a site. */
const TERMINAL_PROCEDURES: ReadonlySet<string> = new Set([
  'events.getContract',
  'sync.getContract',
  'sync.push',
  'sync.status',
]);

/** Reads whose omitted `siteId` is safe: they use the session site, or the shared catalog and supplier debts. */
export const SITE_OPTIONAL_BY_DESIGN: readonly string[] = [
  'cashSessions.getActive',
  'cashSessions.myPace',
  'cashSessions.myShiftSummary',
  'pharmacy.genericAlternatives',
  'pharmacy.getEnvironmentalReport',
  'pharmacy.getFneMonthlyReport',
  'pharmacy.listEnvironmentalLogs',
  'products.getById',
  'products.list',
  'products.lookupByBarcode',
  'products.search',
  'providerPayables.availablePurchases',
  'reports.accounting.vouchers',
  'reports.profit.margin',
];

export function isBusinessWideProcedure(path: string): boolean {
  if (TERMINAL_PROCEDURES.has(path)) return false;
  return (
    BUSINESS_WIDE_PROCEDURES.includes(path) ||
    BUSINESS_WIDE_ROUTERS.some(prefix => path.startsWith(prefix))
  );
}

/** Every procedure this module confines, so a test can check each one still exists. */
export const PAIRED_SITE_PROCEDURES: readonly string[] = [
  ...GUARD_BY_PATH.keys(),
  ...OPTIONAL_SITE_FILTERS,
  ...BUSINESS_WIDE_PROCEDURES,
  ...TERMINAL_PROCEDURES,
];

/** Site that owns the record the input names, or undefined when nothing has to be compared. */
export function resolveInputRecordSite(
  db: DatabaseInstance,
  tenantId: string,
  path: string,
  input: Record<string, unknown>
): string | null | undefined {
  const guard = GUARD_BY_PATH.get(path);
  const recordId = guard && input[guard.inputKey];
  // Some schemas trim ids, so a padded one must not slip past the lookup.
  return typeof recordId === 'string' ? guard?.lookup(db, tenantId, recordId.trim()) : undefined;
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
