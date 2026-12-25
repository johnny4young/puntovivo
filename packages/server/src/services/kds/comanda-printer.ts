/**
 * Station-routed thermal kitchen comanda builders and transactional outbox enqueue.
 *
 * Pure ESC/POS documents render orders and voids per kitchen station and enqueue
 * into `hardware_outbox` inside the same SQLite transaction as the KDS submission
 * or void event so kitchen paper never silently drops on crash.
 */
import { and, asc, eq, inArray, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import {
  hardwareOutbox,
  kdsOrderEvents,
  kdsOrderLines,
  kdsOrders,
  kdsStations,
  sitePeripherals,
  tenants,
  users,
  type KdsModifierSnapshot,
  type KdsStationPrinterConfig,
} from '../../db/schema.js';
import {
  buildEscPosBytes,
  type EscPosCharset,
  type ReceiptDocument,
  type ReceiptLine,
} from '../peripherals/escpos/byte-builder.js';
import { createModuleLogger } from '../../logging/logger.js';
import { comandaMayHavePrinted } from './comanda-paper.js';
import { readDishDemand, type DishDemand } from './shared-dish.js';

const log = createModuleLogger('services/kds/comanda-printer');

/** From this payload version on, a job remembers whether an attempt may have printed. */
const PAPER_MARK_VERSION = 2;
/** After this long the kitchen may have resolved the order by voice, so the paper says so. */
const LATE_COMANDA_MS = 10 * 60_000;

const COURSE_LABELS_ES: Record<string, string> = {
  starter: 'ENTRADAS',
  main: 'FUERTES',
  dessert: 'POSTRES',
  drink: 'BEBIDAS',
  other: 'OTROS',
};

const COURSE_ORDER = ['starter', 'main', 'dessert', 'drink', 'other'] as const;

export interface KitchenComandaLineInput {
  productName: string;
  quantity: number;
  unitLabel?: string | null | undefined;
  courseKey?: string | null | undefined;
  dinerLabel?: string | null | undefined;
  modifiers?: readonly KdsModifierSnapshot[] | undefined;
  notes?: string | null | undefined;
}

export interface KitchenComandaInput {
  stationName: string;
  stationCode: string;
  tableLabel?: string | null | undefined;
  saleNumber: string;
  roundLabel?: string | null | undefined;
  waiterName?: string | null | undefined;
  timestampIso: string;
  timezone?: string | null | undefined;
  lines: readonly KitchenComandaLineInput[];
  orderNotes?: string | null | undefined;
  isLate?: boolean | undefined;
}

export interface KitchenVoidTicketInput {
  stationName: string;
  stationCode: string;
  tableLabel?: string | null | undefined;
  saleNumber: string;
  actorName?: string | null | undefined;
  reason: 'discard' | 'void';
  timestampIso: string;
  timezone?: string | null | undefined;
  lines: readonly Array<{
    productName: string;
    quantity: number;
    dinerLabel?: string | null | undefined;
  }>[number][];
}

function formatKitchenTime(iso: string, timezone?: string | null | undefined): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso.slice(11, 16);
  if (timezone) {
    try {
      return new Intl.DateTimeFormat('en-GB', {
        timeZone: timezone,
        hour: '2-digit',
        minute: '2-digit',
        hour12: false,
      }).format(date);
    } catch {
      // Fall back to local process time if timezone identifier is invalid.
    }
  }
  const hh = String(date.getHours()).padStart(2, '0');
  const mm = String(date.getMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

function resolveTenantTimezone(tx: DatabaseInstance, tenantId: string): string | undefined {
  const row = tx
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  const tz = (row?.settings as Record<string, unknown> | null | undefined)?.timezone;
  return typeof tz === 'string' && tz.trim().length > 0 ? tz.trim() : undefined;
}

function formatModifierLine(modifier: KdsModifierSnapshot): string {
  const qty = modifier.quantity > 1 ? `${modifier.quantity}x ` : '';
  if (modifier.kind === 'without') return `  - SIN ${modifier.name.toUpperCase()}`;
  if (modifier.kind === 'extra') return `  + ${qty}${modifier.name}`;
  return `  * ${qty}${modifier.name}`;
}

/** Pure ESC/POS document for a kitchen preparation ticket routed to one station. */
export function buildKitchenComandaDocument(input: KitchenComandaInput): ReceiptDocument {
  const lines: ReceiptLine[] = [];

  lines.push({
    text: input.stationName.toUpperCase(),
    align: 'center',
    bold: true,
    doubleHeight: true,
  });
  lines.push({ text: 'COMANDA DE COCINA', align: 'center', bold: true });
  if (input.isLate) {
    lines.push({ text: 'IMPRESION TARDIA', align: 'center', bold: true });
    lines.push({ text: 'VERIFIQUE ANTES DE PREPARAR', align: 'center', bold: true });
  }
  lines.push({ text: '--------------------------------' });
  lines.push({
    text: `Mesa: ${input.tableLabel?.trim() || 'Para llevar'}`,
    bold: true,
    doubleHeight: true,
  });
  lines.push({
    text: `Cuenta: ${input.saleNumber}   Hora: ${formatKitchenTime(input.timestampIso, input.timezone)}`,
  });
  if (input.roundLabel) {
    lines.push({ text: `Ronda: ${input.roundLabel}`, bold: true });
  }
  if (input.waiterName) {
    lines.push({ text: `Mesero: ${input.waiterName}` });
  }
  lines.push({ text: '--------------------------------' });

  const grouped = new Map<string, KitchenComandaLineInput[]>();
  for (const item of input.lines) {
    const key = item.courseKey && COURSE_LABELS_ES[item.courseKey] ? item.courseKey : 'other';
    const bucket = grouped.get(key) ?? [];
    bucket.push(item);
    grouped.set(key, bucket);
  }

  const orderedCourses = COURSE_ORDER.filter(key => grouped.has(key));
  for (const courseKey of orderedCourses) {
    const courseLines = grouped.get(courseKey) ?? [];
    if (orderedCourses.length > 1 || courseKey !== 'other') {
      lines.push({ text: `[ ${COURSE_LABELS_ES[courseKey]} ]`, bold: true });
    }
    for (const item of courseLines) {
      const unitSuffix = item.unitLabel ? ` ${item.unitLabel}` : '';
      const dinerSuffix = item.dinerLabel ? ` (${item.dinerLabel})` : '';
      lines.push({
        text: `${item.quantity}${unitSuffix} x ${item.productName}${dinerSuffix}`,
        bold: true,
      });
      for (const mod of item.modifiers ?? []) {
        lines.push({ text: formatModifierLine(mod) });
      }
      if (item.notes?.trim()) {
        lines.push({ text: `  Nota: ${item.notes.trim()}` });
      }
    }
    lines.push({ text: '' });
  }

  if (input.orderNotes?.trim()) {
    lines.push({ text: '--------------------------------' });
    lines.push({ text: `Nota general: ${input.orderNotes.trim()}`, bold: true });
  }

  lines.push({ text: '' });
  return { lines, cut: true, kickDrawer: false };
}

/** Pure ESC/POS document warning a kitchen station that submitted items were voided. */
export function buildKitchenVoidDocument(input: KitchenVoidTicketInput): ReceiptDocument {
  const lines: ReceiptLine[] = [
    { text: '*** ANULACION ***', align: 'center', bold: true, doubleHeight: true },
    { text: 'NO PREPARAR', align: 'center', bold: true },
    { text: input.stationName.toUpperCase(), align: 'center', bold: true },
    { text: '--------------------------------' },
    { text: `Mesa: ${input.tableLabel?.trim() || 'Para llevar'}`, bold: true },
    {
      text: `Cuenta: ${input.saleNumber}   Hora: ${formatKitchenTime(input.timestampIso, input.timezone)}`,
    },
    { text: `Motivo: ${input.reason === 'discard' ? 'Cuenta descartada' : 'Venta anulada'}` },
  ];
  if (input.actorName) {
    lines.push({ text: `Responsable: ${input.actorName}` });
  }
  lines.push({ text: '--------------------------------' });
  for (const item of input.lines) {
    const diner = item.dinerLabel ? ` (${item.dinerLabel})` : '';
    lines.push({ text: `ANULAR ${item.quantity} x ${item.productName}${diner}`, bold: true });
  }
  lines.push({ text: '' });
  return { lines, cut: true, kickDrawer: false };
}

function hasActiveStationPrinter(
  config: KdsStationPrinterConfig | null | undefined
): config is KdsStationPrinterConfig & { mode: 'site_printer' | 'tcp' } {
  return Boolean(config && (config.mode === 'site_printer' || config.mode === 'tcp'));
}

function resolveSitePrinterPeripheral(
  tx: DatabaseInstance,
  tenantId: string,
  siteId: string
): { id: string; paperWidth?: '58mm' | '80mm'; characterSet?: EscPosCharset } | null {
  const row = tx
    .select({ id: sitePeripherals.id, config: sitePeripherals.config })
    .from(sitePeripherals)
    .where(
      and(
        eq(sitePeripherals.tenantId, tenantId),
        eq(sitePeripherals.siteId, siteId),
        eq(sitePeripherals.kind, 'printer'),
        eq(sitePeripherals.isActive, true)
      )
    )
    .get();
  if (!row) return null;
  const cfg = (row.config ?? {}) as Record<string, unknown>;
  return {
    id: row.id,
    ...(cfg.paperWidth === '58mm' || cfg.paperWidth === '80mm'
      ? { paperWidth: cfg.paperWidth }
      : {}),
    ...(typeof cfg.characterSet === 'string'
      ? { characterSet: cfg.characterSet as EscPosCharset }
      : {}),
  };
}

const MAX_TICKET_COPIES = 3;
const comandaKeyBase = (orderId: string): string => `kds-comanda:${orderId}`;
const ticketCopyKey = (base: string, copy: number): string => `${base}:c${copy}`;

/** Every outbox key the comanda of one kitchen order can have; void tickets use another base. */
export function stationComandaKeys(orderId: string): string[] {
  return Array.from({ length: MAX_TICKET_COPIES }, (_, index) =>
    ticketCopyKey(comandaKeyBase(orderId), index + 1)
  );
}

function insertComandaOutboxJob(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    siteId: string;
    saleId: string;
    stationCode: string;
    stationName: string;
    orderId: string;
    ticketKind: 'order' | 'void';
    printerConfig: KdsStationPrinterConfig & { mode: 'site_printer' | 'tcp' };
    document: ReceiptDocument;
    idempotencyBase: string;
    now: string;
  }
): string[] {
  const sitePeripheral =
    args.printerConfig.mode === 'site_printer'
      ? resolveSitePrinterPeripheral(tx, args.tenantId, args.siteId)
      : null;
  const paperWidth = sitePeripheral?.paperWidth ?? args.printerConfig.paperWidth ?? '80mm';
  const characterSet: EscPosCharset =
    sitePeripheral?.characterSet ?? args.printerConfig.characterSet ?? 'cp858';
  const copies = Math.max(
    1,
    Math.min(MAX_TICKET_COPIES, Math.trunc(args.printerConfig.copies ?? 1))
  );
  const bytes = buildEscPosBytes(args.document, { paperWidth, characterSet });
  const peripheralId = sitePeripheral?.id ?? null;

  const insertedIds: string[] = [];
  for (let copy = 1; copy <= copies; copy += 1) {
    const idempotencyKey = ticketCopyKey(args.idempotencyBase, copy);
    const existing = tx
      .select({ id: hardwareOutbox.id })
      .from(hardwareOutbox)
      .where(
        and(
          eq(hardwareOutbox.tenantId, args.tenantId),
          eq(hardwareOutbox.kind, 'print-kitchen-ticket'),
          eq(hardwareOutbox.idempotencyKey, idempotencyKey)
        )
      )
      .get();
    if (existing) continue;

    const id = nanoid();
    tx.insert(hardwareOutbox)
      .values({
        id,
        tenantId: args.tenantId,
        status: 'queued',
        kind: 'print-kitchen-ticket',
        peripheralId,
        payload: {
          kind: 'print-kitchen-ticket',
          document: args.document,
          escposBytes: Array.from(bytes),
          saleId: args.saleId,
          siteId: args.siteId,
          stationCode: args.stationCode,
          stationName: args.stationName,
          orderId: args.orderId,
          ticketKind: args.ticketKind,
          stationPrinterConfig: args.printerConfig,
          ticketFormat: { paperWidth, characterSet },
        },
        payloadVersion: PAPER_MARK_VERSION,
        attempts: 0,
        priority: args.ticketKind === 'void' ? 10 : 5,
        idempotencyKey,
        createdAt: args.now,
        updatedAt: args.now,
      })
      .run();
    insertedIds.push(id);
  }
  return insertedIds;
}

function buildStationComanda(
  db: DatabaseInstance,
  args: Omit<KitchenComandaInput, 'waiterName' | 'timezone'> & {
    tenantId: string;
    actorId: string | null;
  }
): ReceiptDocument {
  const { tenantId, actorId, ...input } = args;
  const actor = actorId
    ? db
        .select({ name: users.name })
        .from(users)
        .where(and(eq(users.id, actorId), eq(users.tenantId, tenantId)))
        .get()
    : undefined;
  return buildKitchenComandaDocument({
    ...input,
    waiterName: actor?.name ?? null,
    timezone: resolveTenantTimezone(db, tenantId),
  });
}

/**
 * Enqueue ESC/POS comanda print jobs for newly submitted KDS station tickets whose
 * station has a thermal printer configured. Synchronous inside the sale/round tx.
 */
export function enqueueStationComandaInTransaction(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    siteId: string;
    actorId: string;
    saleId: string;
    saleNumber: string;
    tableLabel: string | null;
    orderId: string;
    stationCode: string;
    stationName: string;
    printerConfig: KdsStationPrinterConfig | null | undefined;
    roundLabel: string | null;
    orderNotes: string | null;
    lines: readonly KitchenComandaLineInput[];
    now: string;
  }
): string[] {
  if (!hasActiveStationPrinter(args.printerConfig) || args.lines.length === 0) return [];
  const document = buildStationComanda(tx, {
    tenantId: args.tenantId,
    actorId: args.actorId,
    stationName: args.stationName,
    stationCode: args.stationCode,
    tableLabel: args.tableLabel,
    saleNumber: args.saleNumber,
    roundLabel: args.roundLabel,
    timestampIso: args.now,
    lines: args.lines,
    orderNotes: args.orderNotes,
  });
  return insertComandaOutboxJob(tx, {
    tenantId: args.tenantId,
    siteId: args.siteId,
    saleId: args.saleId,
    stationCode: args.stationCode,
    stationName: args.stationName,
    orderId: args.orderId,
    ticketKind: 'order',
    printerConfig: args.printerConfig,
    document,
    idempotencyBase: comandaKeyBase(args.orderId),
    now: args.now,
  });
}

const linesOf = (args: { tenantId: string; orderId: string }) =>
  and(eq(kdsOrderLines.tenantId, args.tenantId), eq(kdsOrderLines.orderId, args.orderId));

function readOrderDemand(
  db: DatabaseInstance,
  args: { tenantId: string; orderId: string }
): Map<string, DishDemand> {
  const lines = db
    .select({
      id: kdsOrderLines.id,
      status: kdsOrderLines.status,
      sourceSaleItemId: kdsOrderLines.sourceSaleItemId,
      productId: kdsOrderLines.productId,
    })
    .from(kdsOrderLines)
    .where(linesOf(args))
    .all();
  return readDishDemand(db, args.tenantId, lines);
}

const nothingToCook = (demand: ReadonlyMap<string, DishDemand>): boolean =>
  demand.size > 0 && [...demand.values()].every(value => value === 'dropped');

export type QueuedComandaAction =
  { action: 'print' | 'cancel' } | { action: 'rebuild'; document: ReceiptDocument };

/**
 * What a queued comanda must do now, since its lines may have been voided while it waited.
 * `print` keeps the stored bytes; `rebuild` lists only the dishes still wanted.
 */
export function resolveQueuedComanda(
  db: DatabaseInstance,
  args: { tenantId: string; siteId: string; orderId: string; nowMs: number }
): QueuedComandaAction {
  const order = db
    .select()
    .from(kdsOrders)
    .where(
      and(
        eq(kdsOrders.id, args.orderId),
        eq(kdsOrders.tenantId, args.tenantId),
        eq(kdsOrders.siteId, args.siteId)
      )
    )
    .get();
  if (!order) return { action: 'print' };
  const demand = readOrderDemand(db, args);
  if (demand.size === 0) return { action: 'print' };
  if (nothingToCook(demand)) return { action: 'cancel' };

  const isLate = args.nowMs - Date.parse(order.createdAt) >= LATE_COMANDA_MS;
  const hasDropped = [...demand.values()].includes('dropped');
  if (!hasDropped && !isLate) return { action: 'print' };
  try {
    const lines = db
      .select()
      .from(kdsOrderLines)
      .where(linesOf(args))
      // Line ids are random and share one timestamp; insertion order is the order on the paper.
      .orderBy(asc(sql`rowid`))
      .all();
    const submitted = db
      .select({ actorId: kdsOrderEvents.actorId })
      .from(kdsOrderEvents)
      .where(
        and(
          eq(kdsOrderEvents.tenantId, args.tenantId),
          eq(kdsOrderEvents.siteId, args.siteId),
          eq(kdsOrderEvents.orderId, args.orderId),
          eq(kdsOrderEvents.kind, 'submitted')
        )
      )
      .get();
    return {
      action: 'rebuild',
      document: buildStationComanda(db, {
        tenantId: args.tenantId,
        actorId: submitted?.actorId ?? null,
        stationName: order.stationName ?? order.station,
        stationCode: order.station,
        tableLabel: order.tableLabel,
        saleNumber: order.saleNumber,
        roundLabel: lines[0]?.roundLabel ?? null,
        timestampIso: order.createdAt,
        lines: lines.filter(line => demand.get(line.id) !== 'dropped'),
        orderNotes: order.notes,
        isLate,
      }),
    };
  } catch (err) {
    // Without the notice the stored paper is still right; with a dropped dish it is not.
    if (hasDropped) throw err;
    log.warn({ err, orderId: args.orderId }, 'late kitchen comanda printed without its notice');
    return { action: 'print' };
  }
}

interface ReleasedLine {
  id: string;
  productName: string;
  quantity: number;
  dinerLabel?: string | null | undefined;
}

/**
 * Closes the comanda jobs that have nothing left to cook and returns the lines
 * the kitchen must be told to stop preparing.
 *
 * | Dish    | Waiting comanda   | Void ticket                  |
 * | ------- | ----------------- | ---------------------------- |
 * | wanted  | prints it         | no                           |
 * | dropped | leaves it out     | if a copy may be on paper    |
 * | unknown | prints it         | yes: the kitchen has to ask  |
 */
function settleComandaForVoid(
  tx: DatabaseInstance,
  args: { tenantId: string; orderId: string; now: string; lines: readonly ReleasedLine[] }
): ReleasedLine[] {
  const ownJobs = and(
    eq(hardwareOutbox.tenantId, args.tenantId),
    eq(hardwareOutbox.kind, 'print-kitchen-ticket'),
    inArray(hardwareOutbox.idempotencyKey, stationComandaKeys(args.orderId))
  );
  const jobs = tx.select().from(hardwareOutbox).where(ownJobs).all();
  const demand = readOrderDemand(tx, args);
  if (nothingToCook(demand)) {
    tx.update(hardwareOutbox)
      .set({ status: 'cancelled', nextRetryAt: null, updatedAt: args.now })
      .where(
        and(
          ownJobs,
          inArray(hardwareOutbox.status, ['queued', 'retrying', 'failed', 'dead_letter'])
        )
      )
      .run();
  }
  // Without jobs, or with jobs older than the mark, an extra void ticket is the safe answer.
  const mayBeOnPaper =
    jobs.length === 0 ||
    jobs.some(job => job.payloadVersion < PAPER_MARK_VERSION || comandaMayHavePrinted(job));
  return args.lines.filter(line => {
    const value = demand.get(line.id);
    return value === 'unknown' || (value === 'dropped' && mayBeOnPaper);
  });
}

/**
 * Enqueue ESC/POS void tickets for the dishes no check waits for any more.
 */
export function enqueueStationVoidTicketInTransaction(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    siteId: string;
    actorId: string;
    saleId: string;
    saleNumber: string;
    tableLabel: string | null;
    orderId: string;
    stationCode: string;
    stationName: string;
    reason: 'discard' | 'void';
    lines: readonly ReleasedLine[];
    now: string;
  }
): string[] {
  const lines = settleComandaForVoid(tx, args);
  if (lines.length === 0) return [];
  const station = tx
    .select({ printerConfig: kdsStations.printerConfig })
    .from(kdsStations)
    .where(
      and(
        eq(kdsStations.tenantId, args.tenantId),
        eq(kdsStations.siteId, args.siteId),
        eq(kdsStations.code, args.stationCode)
      )
    )
    .get();
  if (!hasActiveStationPrinter(station?.printerConfig)) return [];

  const actor = tx
    .select({ name: users.name })
    .from(users)
    .where(and(eq(users.id, args.actorId), eq(users.tenantId, args.tenantId)))
    .get();
  const timezone = resolveTenantTimezone(tx, args.tenantId);
  const document = buildKitchenVoidDocument({
    stationName: args.stationName,
    stationCode: args.stationCode,
    tableLabel: args.tableLabel,
    saleNumber: args.saleNumber,
    actorName: actor?.name ?? null,
    reason: args.reason,
    timestampIso: args.now,
    timezone,
    lines,
  });
  return insertComandaOutboxJob(tx, {
    tenantId: args.tenantId,
    siteId: args.siteId,
    saleId: args.saleId,
    stationCode: args.stationCode,
    stationName: args.stationName,
    orderId: args.orderId,
    ticketKind: 'void',
    printerConfig: station.printerConfig,
    document,
    idempotencyBase: `kds-void:${args.orderId}:sale-${args.saleId}`,
    now: args.now,
  });
}

/** Helper to look up station printer configs in bulk for a list of station codes. */
export function loadStationPrinterConfigs(
  tx: DatabaseInstance,
  tenantId: string,
  siteId: string,
  stationCodes: readonly string[]
): Map<string, KdsStationPrinterConfig | null> {
  if (stationCodes.length === 0) return new Map();
  const rows = tx
    .select({ code: kdsStations.code, printerConfig: kdsStations.printerConfig })
    .from(kdsStations)
    .where(
      and(
        eq(kdsStations.tenantId, tenantId),
        eq(kdsStations.siteId, siteId),
        inArray(kdsStations.code, [...stationCodes])
      )
    )
    .all();
  return new Map(rows.map(row => [row.code, row.printerConfig ?? null]));
}
