/** Authoritative promotion lifecycle, eligibility and checkout pricing. */
import { createHash } from 'node:crypto';
import { and, asc, desc, eq, gt, inArray, isNull, lte, or, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../db/index.js';
import {
  categories,
  customers,
  inventoryLots,
  pharmacyProductProfiles,
  priceSuggestions,
  products,
  promotions,
  saleItemPromotions,
  sites,
  tenants,
} from '../db/schema.js';
import { throwServerError } from '../lib/errorCodes.js';
import { roundMoney } from '../lib/money.js';
import { writeAuditLog } from './audit-logs.js';
import { isLotExpiredAt } from './inventory-lots/index.js';
import { resolveUtcDayWindow } from './reports/day-window.js';
import { listLotsForProduct } from './inventory-lots/queries.js';
import { assertTenantBusinessClockCurrent } from './pharmacy/business-clock.js';
import { enqueueSyncInTransaction, type EnqueueSyncContext } from './sync/enqueue.js';
import {
  calculateTaxComponentSnapshots,
  type TaxComponentDefinition,
  type TaxComponentSnapshot,
} from './tax-components.js';

export const MAX_STACKED_PROMOTIONS = 10;

export interface PromotionRuleInput {
  name: string;
  ruleKind?: 'percentage' | 'fixed_amount' | 'nxm' | undefined;
  discountPct?: number | undefined;
  discountAmount?: number | null | undefined;
  buyQuantity?: number | null | undefined;
  payQuantity?: number | null | undefined;
  siteId?: string | null | undefined;
  productId?: string | null | undefined;
  categoryId?: string | null | undefined;
  combineCategoryProducts?: boolean | undefined;
  customerId?: string | null | undefined;
  minQuantity: number;
  startsAt?: string | null | undefined;
  endsAt?: string | null | undefined;
  scheduleDays?: number[] | null | undefined;
  scheduleStartTime?: string | null | undefined;
  scheduleEndTime?: string | null | undefined;
  priority: number;
  combinable: boolean;
}

export interface SettledLinePromotionGrant {
  promotionId: string;
  discountAmount: number;
  combinable: boolean;
}

export interface PromotionPricingLine {
  lineKey: string;
  productId: string;
  categoryId: string | null;
  quantity: number;
  normalizedQuantity: number;
  unitPrice: number;
  manualDiscountRate: number;
  taxComponents: readonly TaxComponentDefinition[];
  tracksLots: boolean;
  /** Optional per-line evaluation instant (e.g. restaurant round submittedAt). */
  pricedAt?: string | undefined;
  /** Optional per-line customer override for multi-check / whole-table quoting. */
  customerId?: string | null | undefined;
  /** Frozen sibling line already settled on another check of the same restaurant service. */
  settled?: boolean | undefined;
  /** Immutable promotion grants persisted on a settled sibling line. */
  settledPromotions?: readonly SettledLinePromotionGrant[] | undefined;
  /** Exact pre-promotion total reconstructed for a settled sibling line. */
  settledPrePromoTotal?: number | undefined;
  /** When false, line contributes to pools only and is excluded from quote output and fingerprint. */
  includeInOutput?: boolean | undefined;
  /** Frozen allocations for a persisted draft; fresh carts omit this and use FEFO. */
  lotAllocations?: readonly {
    lotId: string;
    quantity: number;
    sellable: boolean;
  }[];
  /** Frozen cent-conserved totals for a persisted draft line when no promotion applies. */
  frozenDraftTotals?: {
    lineBase: number;
    lineTax: number;
    lineTotal: number;
    components: TaxComponentSnapshot[];
  };
}

export interface AppliedPromotionSnapshot {
  promotionId: string;
  promotionVersion: number;
  name: string;
  discountPct: number;
  discountAmount: number;
  priority: number;
  combinable: boolean;
  position: number;
  source: 'manual' | 'expiry';
  sourceLotId: string | null;
}

export interface PromotionPricedLine {
  lineKey: string;
  productId: string;
  manualDiscountRate: number;
  effectiveDiscountRate: number;
  lineBase: number;
  lineTax: number;
  lineTotal: number;
  taxComponents: TaxComponentSnapshot[];
  promotionDiscountAmount: number;
  promotions: AppliedPromotionSnapshot[];
}

export interface PromotionCheckoutQuote {
  fingerprint: string;
  subtotal: number;
  taxAmount: number;
  total: number;
  promotionDiscountAmount: number;
  lines: PromotionPricedLine[];
}

type PromotionRow = typeof promotions.$inferSelect;
type PromotionSyncContext = Pick<EnqueueSyncContext, 'envelope' | 'deviceId'>;

function enqueuePromotionChange(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    id: string;
    operation: 'create' | 'update';
    sync?: PromotionSyncContext | undefined;
  }
): string {
  const row = tx
    .select()
    .from(promotions)
    .where(and(eq(promotions.tenantId, args.tenantId), eq(promotions.id, args.id)))
    .get();
  if (!row) promotionError('PROMOTION_NOT_FOUND', 'Promotion not found after mutation');
  return enqueueSyncInTransaction(
    {
      db: tx,
      tenantId: args.tenantId,
      envelope: args.sync?.envelope ?? null,
      deviceId: args.sync?.deviceId ?? null,
    },
    {
      entityType: 'promotions',
      entityId: row.id,
      operation: args.operation,
      data: { ...row },
    }
  ).id;
}

function promotionError(
  errorCode:
    | 'PROMOTION_NOT_FOUND'
    | 'PROMOTION_TARGET_INVALID'
    | 'PROMOTION_STATE_INVALID'
    | 'PROMOTION_QUOTE_STALE'
    | 'PROMOTION_EXPIRY_PHARMACY_FORBIDDEN',
  message: string,
  details?: Record<string, unknown>
): never {
  throwServerError({ trpcCode: 'BAD_REQUEST', errorCode, message, details });
}

function normalizeNullable(value: string | null | undefined): string | null {
  return value && value.trim().length > 0 ? value.trim() : null;
}

const SQLITE_UTC_TIMESTAMP_RE = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}(?:\.\d+)?$/;

/** Normalize ISO-8601 offsets and SQLite CURRENT_TIMESTAMP strings to canonical UTC ISO-8601. */
export function normalizeToUtcIso(value: string): string {
  const trimmed = value.trim();
  const candidate = SQLITE_UTC_TIMESTAMP_RE.test(trimmed)
    ? `${trimmed.replace(' ', 'T')}Z`
    : trimmed;
  const epoch = Date.parse(candidate);
  if (!Number.isFinite(epoch)) {
    return trimmed;
  }
  return new Date(epoch).toISOString();
}

function normalizeTimestamp(value: string | null | undefined): string | null {
  const normalized = normalizeNullable(value);
  if (!normalized) return null;
  const candidate = SQLITE_UTC_TIMESTAMP_RE.test(normalized)
    ? `${normalized.replace(' ', 'T')}Z`
    : normalized;
  const epoch = Date.parse(candidate);
  if (!Number.isFinite(epoch)) {
    promotionError('PROMOTION_TARGET_INVALID', 'Promotion dates must be valid timestamps');
  }
  return new Date(epoch).toISOString();
}

const WEEKDAY_INDEX: Record<string, number> = {
  Sun: 0,
  Mon: 1,
  Tue: 2,
  Wed: 3,
  Thu: 4,
  Fri: 5,
  Sat: 6,
};

const TIME_HHMM_RE = /^([01]\d|2[0-3]):[0-5]\d$/;

function normalizeScheduleDays(days: number[] | null | undefined): number[] | null {
  if (!days || days.length === 0) return null;
  const unique = [...new Set(days)].sort((a, b) => a - b);
  if (unique.some(day => !Number.isInteger(day) || day < 0 || day > 6)) {
    promotionError('PROMOTION_TARGET_INVALID', 'Schedule days must be integers between 0 and 6');
  }
  return unique;
}

function normalizeTimeOfDay(value: string | null | undefined): string | null {
  const trimmed = normalizeNullable(value);
  if (!trimmed) return null;
  if (!TIME_HHMM_RE.test(trimmed)) {
    promotionError('PROMOTION_TARGET_INVALID', 'Schedule time must follow HH:MM 24-hour format');
  }
  return trimmed;
}

/** Evaluate optional recurring weekday + time-of-day window in the business timezone. */
export function isPromotionScheduledAt(
  rule: Pick<PromotionRow, 'scheduleDays' | 'scheduleStartTime' | 'scheduleEndTime'>,
  nowIso: string,
  timezone = 'UTC'
): boolean {
  const days = rule.scheduleDays;
  const start = rule.scheduleStartTime;
  const end = rule.scheduleEndTime;
  if ((!days || days.length === 0) && !start && !end) return true;

  const date = new Date(normalizeToUtcIso(nowIso));
  if (!Number.isFinite(date.getTime())) return false;

  let resolvedTz = timezone;
  let parts: Intl.DateTimeFormatPart[];
  try {
    parts = new Intl.DateTimeFormat('en-US', {
      timeZone: resolvedTz,
      weekday: 'short',
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
    }).formatToParts(date);
  } catch {
    resolvedTz = 'UTC';
    parts = new Intl.DateTimeFormat('en-US', {
      timeZone: resolvedTz,
      weekday: 'short',
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
    }).formatToParts(date);
  }

  const weekdayName = parts.find(part => part.type === 'weekday')?.value ?? '';
  const weekday = WEEKDAY_INDEX[weekdayName];
  const dayAllowed = (day: number | undefined) =>
    !days || days.length === 0 || (day !== undefined && days.includes(day));

  if (start && end) {
    const hour = parts.find(part => part.type === 'hour')?.value ?? '00';
    const minute = parts.find(part => part.type === 'minute')?.value ?? '00';
    const hhmm = `${hour.padStart(2, '0')}:${minute.padStart(2, '0')}`;
    if (start < end) {
      return dayAllowed(weekday) && hhmm >= start && hhmm < end;
    }
    // Overnight window: the hours after midnight belong to the day it started.
    if (hhmm >= start) return dayAllowed(weekday);
    if (hhmm < end) return dayAllowed(weekday === undefined ? undefined : (weekday + 6) % 7);
    return false;
  }

  return dayAllowed(weekday);
}

function normalizedRule(input: PromotionRuleInput) {
  const ruleKind = input.ruleKind ?? 'percentage';
  const discountAmount =
    ruleKind === 'fixed_amount' && typeof input.discountAmount === 'number'
      ? roundMoney(input.discountAmount)
      : null;
  const buyQuantity =
    ruleKind === 'nxm' && typeof input.buyQuantity === 'number'
      ? Math.trunc(input.buyQuantity)
      : null;
  const payQuantity =
    ruleKind === 'nxm' && typeof input.payQuantity === 'number'
      ? Math.trunc(input.payQuantity)
      : null;

  let discountPct: number;
  if (ruleKind === 'nxm' && buyQuantity && payQuantity && buyQuantity > payQuantity) {
    // Store the nominal cycle discount so DB CHECK (0 < discount_pct <= 100) holds.
    discountPct = Math.min(
      99.99,
      Math.max(0.01, roundMoney(((buyQuantity - payQuantity) / buyQuantity) * 100))
    );
  } else if (ruleKind === 'fixed_amount') {
    discountPct = 100;
  } else {
    discountPct = roundMoney(input.discountPct ?? 0);
  }

  return {
    name: input.name.trim(),
    ruleKind,
    discountPct,
    discountAmount,
    buyQuantity,
    payQuantity,
    siteId: normalizeNullable(input.siteId),
    productId: normalizeNullable(input.productId),
    categoryId: normalizeNullable(input.categoryId),
    combineCategoryProducts: Boolean(input.combineCategoryProducts),
    customerId: normalizeNullable(input.customerId),
    minQuantity:
      ruleKind === 'nxm' && buyQuantity
        ? Math.max(input.minQuantity, buyQuantity)
        : input.minQuantity,
    // SQLite compares these TEXT values lexicographically. Canonical UTC is
    // therefore part of the persistence contract; retaining arbitrary valid
    // offsets would make chronologically ordered windows compare incorrectly.
    startsAt: normalizeTimestamp(input.startsAt),
    endsAt: normalizeTimestamp(input.endsAt),
    scheduleDays: normalizeScheduleDays(input.scheduleDays),
    scheduleStartTime: normalizeTimeOfDay(input.scheduleStartTime),
    scheduleEndTime: normalizeTimeOfDay(input.scheduleEndTime),
    priority: input.priority,
    combinable: input.combinable,
  };
}

function normalizeRate(value: number): number {
  const normalized = Math.round((value + Number.EPSILON) * 1_000_000) / 1_000_000;
  return Object.is(normalized, -0) ? 0 : normalized;
}

function assertRuleShape(input: ReturnType<typeof normalizedRule>): void {
  if (!input.name || input.name.length > 120) {
    promotionError('PROMOTION_TARGET_INVALID', 'Promotion name is required and must be concise');
  }
  if (input.ruleKind === 'percentage') {
    if (!(input.discountPct > 0) || input.discountPct > 100) {
      promotionError('PROMOTION_TARGET_INVALID', 'Promotion discount must be between 0 and 100');
    }
  } else if (input.ruleKind === 'fixed_amount') {
    if (input.discountAmount === null || !(input.discountAmount > 0)) {
      promotionError(
        'PROMOTION_TARGET_INVALID',
        'Fixed-amount promotions require a positive discount amount'
      );
    }
  } else if (input.ruleKind === 'nxm') {
    if (
      input.buyQuantity === null ||
      input.payQuantity === null ||
      input.buyQuantity < 2 ||
      input.payQuantity < 1 ||
      input.payQuantity >= input.buyQuantity
    ) {
      promotionError(
        'PROMOTION_TARGET_INVALID',
        'NxM promotions require buyQuantity >= 2 and 1 <= payQuantity < buyQuantity'
      );
    }
  }
  if (!(input.minQuantity > 0) || !Number.isFinite(input.minQuantity)) {
    promotionError('PROMOTION_TARGET_INVALID', 'Promotion minimum quantity must be positive');
  }
  if (input.productId && input.categoryId) {
    promotionError(
      'PROMOTION_TARGET_INVALID',
      'A promotion may target a product or a category, not both'
    );
  }
  if (input.combineCategoryProducts && !input.categoryId) {
    promotionError(
      'PROMOTION_TARGET_INVALID',
      'Combining distinct products requires a category target'
    );
  }
  if (input.startsAt && input.endsAt && input.startsAt >= input.endsAt) {
    promotionError('PROMOTION_TARGET_INVALID', 'Promotion end must be after its start');
  }
  const hasStart = input.scheduleStartTime !== null;
  const hasEnd = input.scheduleEndTime !== null;
  if (hasStart !== hasEnd || (hasStart && input.scheduleStartTime === input.scheduleEndTime)) {
    promotionError(
      'PROMOTION_TARGET_INVALID',
      'Recurring schedule requires distinct start and end times'
    );
  }
}

function assertTenantTargets(
  db: DatabaseInstance,
  tenantId: string,
  input: ReturnType<typeof normalizedRule>
): void {
  const targetExists =
    (!input.siteId ||
      Boolean(
        db
          .select({ id: sites.id })
          .from(sites)
          .where(and(eq(sites.id, input.siteId), eq(sites.tenantId, tenantId)))
          .get()
      )) &&
    (!input.productId ||
      Boolean(
        db
          .select({ id: products.id })
          .from(products)
          .where(and(eq(products.id, input.productId), eq(products.tenantId, tenantId)))
          .get()
      )) &&
    (!input.categoryId ||
      Boolean(
        db
          .select({ id: categories.id })
          .from(categories)
          .where(and(eq(categories.id, input.categoryId), eq(categories.tenantId, tenantId)))
          .get()
      )) &&
    (!input.customerId ||
      Boolean(
        db
          .select({ id: customers.id })
          .from(customers)
          .where(
            and(
              eq(customers.id, input.customerId),
              eq(customers.tenantId, tenantId),
              eq(customers.privacyStatus, 'active')
            )
          )
          .get()
      ));
  if (!targetExists) {
    promotionError('PROMOTION_TARGET_INVALID', 'Promotion target does not belong to this business');
  }
}

/** Create an inert draft; activation is always a second explicit action. */
export function createPromotion(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    actorId: string;
    rule: PromotionRuleInput;
    sync?: PromotionSyncContext | undefined;
  }
): PromotionRow {
  const rule = normalizedRule(args.rule);
  assertRuleShape(rule);
  const now = new Date().toISOString();
  const id = nanoid();
  db.transaction(
    tx => {
      assertTenantTargets(tx, args.tenantId, rule);
      tx.insert(promotions)
        .values({
          id,
          tenantId: args.tenantId,
          ...rule,
          status: 'draft',
          source: 'manual',
          version: 1,
          createdBy: args.actorId,
          updatedBy: args.actorId,
          createdAt: now,
          updatedAt: now,
        })
        .run();
      writeAuditLog({
        tx,
        tenantId: args.tenantId,
        actorId: args.actorId,
        action: 'promotion.create',
        resourceType: 'promotion',
        resourceId: id,
        after: { ...rule, status: 'draft', version: 1 },
      });
      enqueuePromotionChange(tx, {
        tenantId: args.tenantId,
        id,
        operation: 'create',
        sync: args.sync,
      });
    },
    { behavior: 'immediate' }
  );
  return db
    .select()
    .from(promotions)
    .where(and(eq(promotions.tenantId, args.tenantId), eq(promotions.id, id)))
    .get()!;
}

export function updatePromotion(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    actorId: string;
    id: string;
    version: number;
    rule: PromotionRuleInput;
    sync?: PromotionSyncContext | undefined;
  }
): PromotionRow {
  const rule = normalizedRule(args.rule);
  assertRuleShape(rule);
  const now = new Date().toISOString();
  db.transaction(
    tx => {
      const current = tx
        .select()
        .from(promotions)
        .where(and(eq(promotions.tenantId, args.tenantId), eq(promotions.id, args.id)))
        .get();
      if (!current) promotionError('PROMOTION_NOT_FOUND', 'Promotion not found');
      if (current.source !== 'manual' || !['draft', 'paused'].includes(current.status)) {
        promotionError(
          'PROMOTION_STATE_INVALID',
          'Only draft or paused manual promotions can be edited'
        );
      }
      assertTenantTargets(tx, args.tenantId, rule);
      const updated = tx
        .update(promotions)
        .set({
          ...rule,
          version: current.version + 1,
          updatedBy: args.actorId,
          updatedAt: now,
        })
        .where(
          and(
            eq(promotions.tenantId, args.tenantId),
            eq(promotions.id, args.id),
            eq(promotions.version, args.version),
            eq(promotions.status, current.status)
          )
        )
        .run();
      if (updated.changes !== 1) {
        promotionError('PROMOTION_STATE_INVALID', 'Promotion changed; reload before editing');
      }
      writeAuditLog({
        tx,
        tenantId: args.tenantId,
        actorId: args.actorId,
        action: 'promotion.update',
        resourceType: 'promotion',
        resourceId: args.id,
        before: current,
        after: { ...rule, version: current.version + 1 },
      });
      enqueuePromotionChange(tx, {
        tenantId: args.tenantId,
        id: args.id,
        operation: 'update',
        sync: args.sync,
      });
    },
    { behavior: 'immediate' }
  );
  return db
    .select()
    .from(promotions)
    .where(and(eq(promotions.tenantId, args.tenantId), eq(promotions.id, args.id)))
    .get()!;
}

const ALLOWED_TRANSITIONS: Record<PromotionRow['status'], readonly PromotionRow['status'][]> = {
  draft: ['active', 'archived'],
  active: ['paused', 'archived'],
  paused: ['active', 'archived'],
  archived: [],
};

export function transitionPromotion(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    actorId: string;
    id: string;
    version: number;
    status: PromotionRow['status'];
    sync?: PromotionSyncContext | undefined;
  }
): PromotionRow {
  const now = new Date().toISOString();
  db.transaction(
    tx => {
      const current = tx
        .select()
        .from(promotions)
        .where(and(eq(promotions.tenantId, args.tenantId), eq(promotions.id, args.id)))
        .get();
      if (!current) promotionError('PROMOTION_NOT_FOUND', 'Promotion not found');
      if (!ALLOWED_TRANSITIONS[current.status].includes(args.status)) {
        promotionError('PROMOTION_STATE_INVALID', 'Promotion status transition is not allowed', {
          current: current.status,
          requested: args.status,
        });
      }
      if (args.status === 'active') {
        assertTenantTargets(tx, args.tenantId, normalizedRule(current));
      }
      const updated = tx
        .update(promotions)
        .set({
          status: args.status,
          version: current.version + 1,
          updatedBy: args.actorId,
          updatedAt: now,
        })
        .where(
          and(
            eq(promotions.tenantId, args.tenantId),
            eq(promotions.id, args.id),
            eq(promotions.version, args.version),
            eq(promotions.status, current.status)
          )
        )
        .run();
      if (updated.changes !== 1) {
        promotionError('PROMOTION_STATE_INVALID', 'Promotion changed; reload before continuing');
      }
      writeAuditLog({
        tx,
        tenantId: args.tenantId,
        actorId: args.actorId,
        action: 'promotion.status_changed',
        resourceType: 'promotion',
        resourceId: args.id,
        before: { status: current.status, version: current.version },
        after: { status: args.status, version: current.version + 1 },
      });
      enqueuePromotionChange(tx, {
        tenantId: args.tenantId,
        id: args.id,
        operation: 'update',
        sync: args.sync,
      });
    },
    { behavior: 'immediate' }
  );
  return db
    .select()
    .from(promotions)
    .where(and(eq(promotions.tenantId, args.tenantId), eq(promotions.id, args.id)))
    .get()!;
}

export function listPromotions(
  db: DatabaseInstance,
  args: { tenantId: string; page: number; perPage: number; status?: PromotionRow['status'] }
) {
  const condition = args.status
    ? and(eq(promotions.tenantId, args.tenantId), eq(promotions.status, args.status))
    : eq(promotions.tenantId, args.tenantId);
  const items = db
    .select({
      promotion: promotions,
      siteName: sites.name,
      productName: products.name,
      categoryName: categories.name,
      customerName: customers.name,
    })
    .from(promotions)
    .leftJoin(sites, and(eq(sites.id, promotions.siteId), eq(sites.tenantId, args.tenantId)))
    .leftJoin(
      products,
      and(eq(products.id, promotions.productId), eq(products.tenantId, args.tenantId))
    )
    .leftJoin(
      categories,
      and(eq(categories.id, promotions.categoryId), eq(categories.tenantId, args.tenantId))
    )
    .leftJoin(
      customers,
      and(eq(customers.id, promotions.customerId), eq(customers.tenantId, args.tenantId))
    )
    .where(condition)
    .orderBy(desc(promotions.updatedAt), desc(promotions.id))
    .limit(args.perPage)
    .offset((args.page - 1) * args.perPage)
    .all()
    .map(({ promotion, ...targetNames }) => ({ ...promotion, ...targetNames }));
  const total = Number(
    db
      .select({ count: sql<number>`count(*)` })
      .from(promotions)
      .where(condition)
      .get()?.count ?? 0
  );
  return { items, total, page: args.page, perPage: args.perPage };
}

/** Manager radar read: identify already-converted lots without a broad list scan. */
export function listExpiryPromotionsForLots(
  db: DatabaseInstance,
  args: { tenantId: string; lotIds: readonly string[] }
) {
  const lotIds = [...new Set(args.lotIds)];
  if (lotIds.length === 0) return [];
  return db
    .select({
      id: promotions.id,
      sourceLotId: promotions.sourceLotId,
      name: promotions.name,
      status: promotions.status,
      discountPct: promotions.discountPct,
      version: promotions.version,
    })
    .from(promotions)
    .where(
      and(
        eq(promotions.tenantId, args.tenantId),
        eq(promotions.source, 'expiry'),
        inArray(promotions.sourceLotId, lotIds),
        sql`${promotions.status} <> 'archived'`
      )
    )
    .orderBy(asc(promotions.sourceLotId), desc(promotions.updatedAt))
    .all();
}

function expiryEndsAt(expiresAt: string | null, timezone: string): string | null {
  if (!expiresAt) return null;
  return /^\d{4}-\d{2}-\d{2}$/.test(expiresAt)
    ? resolveUtcDayWindow(expiresAt, timezone).endExclusiveIso
    : expiresAt;
}

/** Explicit manager approval that converts one informational suggestion. */
export function activateExpirySuggestion(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    actorId: string;
    suggestionId: string;
    sync?: PromotionSyncContext | undefined;
    nowIso?: string | undefined;
    businessDate: string;
    timezone: string;
    countryCode: string;
    localeVersion: number;
  }
): PromotionRow {
  const now = args.nowIso ?? new Date().toISOString();
  const timezone = args.timezone ?? 'UTC';
  const promotionId = nanoid();
  db.transaction(
    tx => {
      assertTenantBusinessClockCurrent(tx, args.tenantId, args);
      const tenant = tx
        .select({ settings: tenants.settings })
        .from(tenants)
        .where(eq(tenants.id, args.tenantId))
        .get();
      const settings = (tenant?.settings ?? {}) as Record<string, unknown>;
      const suggestion = tx
        .select({
          id: priceSuggestions.id,
          status: priceSuggestions.status,
          promotionId: priceSuggestions.promotionId,
          siteId: priceSuggestions.siteId,
          productId: priceSuggestions.productId,
          lotId: priceSuggestions.lotId,
          lotNumber: inventoryLots.lotNumber,
          lotStatus: inventoryLots.status,
          onHand: inventoryLots.onHand,
          expiresAt: inventoryLots.expiresAt,
          discountPct: priceSuggestions.discountPct,
          productName: products.name,
        })
        .from(priceSuggestions)
        .innerJoin(
          inventoryLots,
          and(
            eq(inventoryLots.id, priceSuggestions.lotId),
            eq(inventoryLots.tenantId, args.tenantId)
          )
        )
        .innerJoin(
          products,
          and(eq(products.id, priceSuggestions.productId), eq(products.tenantId, args.tenantId))
        )
        .where(
          and(
            eq(priceSuggestions.tenantId, args.tenantId),
            eq(priceSuggestions.id, args.suggestionId)
          )
        )
        .get();
      if (!suggestion || suggestion.status !== 'active' || suggestion.promotionId) {
        promotionError('PROMOTION_STATE_INVALID', 'Active price suggestion not found');
      }
      const medicineProfile = tx
        .select({ productId: pharmacyProductProfiles.productId })
        .from(pharmacyProductProfiles)
        .where(
          and(
            eq(pharmacyProductProfiles.tenantId, args.tenantId),
            eq(pharmacyProductProfiles.productId, suggestion.productId)
          )
        )
        .get();
      if (settings.businessType === 'pharmacy' || medicineProfile) {
        promotionError(
          'PROMOTION_EXPIRY_PHARMACY_FORBIDDEN',
          'Expiry suggestions cannot become promotions for pharmacy medicines or tenants'
        );
      }
      const existingExpiryPromotion = tx
        .select({ id: promotions.id })
        .from(promotions)
        .where(
          and(
            eq(promotions.tenantId, args.tenantId),
            eq(promotions.source, 'expiry'),
            eq(promotions.sourceLotId, suggestion.lotId),
            sql`${promotions.status} <> 'archived'`
          )
        )
        .get();
      if (existingExpiryPromotion) {
        promotionError(
          'PROMOTION_STATE_INVALID',
          'The lot already has a non-archived expiry promotion'
        );
      }
      if (
        suggestion.lotStatus !== 'active' ||
        suggestion.onHand <= 0 ||
        isLotExpiredAt(suggestion.expiresAt, now, args.businessDate)
      ) {
        promotionError('PROMOTION_STATE_INVALID', 'The suggested lot is no longer sellable');
      }
      tx.insert(promotions)
        .values({
          id: promotionId,
          tenantId: args.tenantId,
          name: `Expiry · ${suggestion.productName} · ${suggestion.lotNumber}`,
          status: 'active',
          discountPct: suggestion.discountPct,
          siteId: suggestion.siteId,
          productId: suggestion.productId,
          categoryId: null,
          customerId: null,
          minQuantity: 1,
          startsAt: now,
          endsAt: expiryEndsAt(suggestion.expiresAt, timezone),
          priority: 1_000,
          combinable: false,
          source: 'expiry',
          sourcePriceSuggestionId: suggestion.id,
          sourceLotId: suggestion.lotId,
          version: 1,
          createdBy: args.actorId,
          updatedBy: args.actorId,
          createdAt: now,
          updatedAt: now,
        })
        .run();
      const converted = tx
        .update(priceSuggestions)
        .set({ status: 'converted', promotionId, updatedAt: now })
        .where(
          and(
            eq(priceSuggestions.tenantId, args.tenantId),
            eq(priceSuggestions.id, suggestion.id),
            eq(priceSuggestions.status, 'active'),
            isNull(priceSuggestions.promotionId)
          )
        )
        .run();
      if (converted.changes !== 1) {
        promotionError('PROMOTION_STATE_INVALID', 'The suggestion changed during approval');
      }
      writeAuditLog({
        tx,
        tenantId: args.tenantId,
        actorId: args.actorId,
        action: 'inventory.lot.discount_promotion_activated',
        resourceType: 'promotion',
        resourceId: promotionId,
        before: { suggestionId: suggestion.id, status: 'active' },
        after: { promotionId, status: 'active', discountPct: suggestion.discountPct },
        metadata: { lotId: suggestion.lotId, productId: suggestion.productId },
      });
      enqueuePromotionChange(tx, {
        tenantId: args.tenantId,
        id: promotionId,
        operation: 'create',
        sync: args.sync,
      });
    },
    { behavior: 'immediate' }
  );
  return db
    .select()
    .from(promotions)
    .where(and(eq(promotions.tenantId, args.tenantId), eq(promotions.id, promotionId)))
    .get()!;
}

function specificity(rule: PromotionRow): number {
  return (
    (rule.sourceLotId ? 1_000 : 0) +
    (rule.productId ? 100 : rule.categoryId ? 80 : 0) +
    (rule.customerId ? 20 : 0) +
    (rule.siteId ? 10 : 0)
  );
}

function candidateSort(a: PromotionRow, b: PromotionRow): number {
  if (a.priority !== b.priority) return b.priority - a.priority;
  const specificityDelta = specificity(b) - specificity(a);
  if (specificityDelta !== 0) return specificityDelta;
  if (a.createdAt !== b.createdAt) return a.createdAt < b.createdAt ? -1 : 1;
  return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
}

function selectCombination(candidates: PromotionRow[]): PromotionRow[] {
  const sorted = [...candidates].sort(candidateSort);
  const first = sorted[0];
  if (!first) return [];
  if (!first.combinable) return [first];
  const selected = [first];
  for (const candidate of sorted.slice(1)) {
    if (!candidate.combinable || selected.length >= MAX_STACKED_PROMOTIONS) break;
    selected.push(candidate);
  }
  return selected;
}

function fingerprintQuote(
  lines: PromotionPricedLine[],
  totals: Omit<PromotionCheckoutQuote, 'fingerprint' | 'lines'>
) {
  const stable = {
    subtotal: totals.subtotal,
    taxAmount: totals.taxAmount,
    total: totals.total,
    promotionDiscountAmount: totals.promotionDiscountAmount,
    lines: lines.map(line => ({
      lineKey: line.lineKey,
      productId: line.productId,
      manualDiscountRate: line.manualDiscountRate,
      effectiveDiscountRate: line.effectiveDiscountRate,
      lineBase: line.lineBase,
      lineTax: line.lineTax,
      lineTotal: line.lineTotal,
      promotions: line.promotions.map(promotion => ({
        id: promotion.promotionId,
        version: promotion.promotionVersion,
        amount: promotion.discountAmount,
      })),
    })),
  };
  return createHash('sha256').update(JSON.stringify(stable)).digest('hex');
}

function isRuleActiveAt(rule: PromotionRow, instantIso: string, timezone: string): boolean {
  const epoch = Date.parse(instantIso);
  if (!Number.isFinite(epoch)) return false;
  if (rule.startsAt) {
    const startEpoch = Date.parse(normalizeToUtcIso(rule.startsAt));
    if (!Number.isFinite(startEpoch) || startEpoch > epoch) return false;
  }
  if (rule.endsAt) {
    const endEpoch = Date.parse(normalizeToUtcIso(rule.endsAt));
    if (!Number.isFinite(endEpoch) || endEpoch <= epoch) return false;
  }
  return isPromotionScheduledAt(rule, instantIso, timezone);
}

function poolKeyFor(rule: PromotionRow, line: PromotionPricingLine): string {
  if (rule.categoryId && rule.combineCategoryProducts) {
    return `cat:${rule.categoryId}`;
  }
  const unitEquiv =
    line.quantity > 0 ? Math.round((line.normalizedQuantity / line.quantity) * 1e6) / 1e6 : 1;
  return `prod:${line.productId}:eq:${unitEquiv}`;
}

function scaleLineToTargetTotal(
  components: readonly TaxComponentDefinition[],
  targetTotal: number
): {
  lineBase: number;
  lineTax: number;
  lineTotal: number;
  components: TaxComponentSnapshot[];
} {
  const safeTotal = roundMoney(Math.max(0, targetTotal));
  const totalRate = components.reduce((sum, component) => sum + component.taxRate, 0);
  const lineBase = totalRate > 0 ? roundMoney(safeTotal / (1 + totalRate / 100)) : safeTotal;
  const lineTax = roundMoney(safeTotal - lineBase);
  const snapshots: TaxComponentSnapshot[] = components.map(component => ({
    ...component,
    taxableAmount: lineBase,
    taxAmount: totalRate > 0 ? roundMoney(lineBase * (component.taxRate / 100)) : 0,
  }));
  const allocated = snapshots.reduce((sum, component) => roundMoney(sum + component.taxAmount), 0);
  const remainder = roundMoney(lineTax - allocated);
  if (remainder > 0 && snapshots.length > 0) {
    let target = 0;
    for (let index = 1; index < snapshots.length; index += 1) {
      if (snapshots[index]!.taxRate > snapshots[target]!.taxRate) target = index;
    }
    snapshots[target] = {
      ...snapshots[target]!,
      taxAmount: roundMoney(snapshots[target]!.taxAmount + remainder),
    };
  } else if (remainder < 0 && snapshots.length > 0) {
    // Subtract negative remainders in 1-cent steps only from positive components so
    // multi-component rounding never produces a negative tax_amount row.
    const order = snapshots
      .map((snapshot, index) => ({ index, taxRate: snapshot.taxRate }))
      .sort((a, b) => b.taxRate - a.taxRate || a.index - b.index)
      .map(entry => entry.index);
    let centsToRemove = Math.round(Math.abs(remainder) * 100);
    while (centsToRemove > 0) {
      let progressed = false;
      for (const index of order) {
        if (centsToRemove <= 0) break;
        const current = snapshots[index]!;
        if (current.taxAmount <= 0) continue;
        snapshots[index] = {
          ...current,
          taxAmount: roundMoney(current.taxAmount - 0.01),
        };
        centsToRemove -= 1;
        progressed = true;
      }
      if (!progressed) break;
    }
  }
  return {
    lineBase,
    lineTax,
    lineTotal: safeTotal,
    components: snapshots,
  };
}

function allocateProportional(budget: number, weights: readonly number[]): number[] {
  const safeBudget = roundMoney(Math.max(0, budget));
  const weightTotal = weights.reduce((sum, weight) => sum + Math.max(0, weight), 0);
  if (safeBudget <= 0 || weightTotal <= 0) {
    return weights.map(() => 0);
  }
  const effectiveBudget = roundMoney(Math.min(safeBudget, weightTotal));
  let lastIndex = -1;
  for (let i = 0; i < weights.length; i += 1) {
    if (weights[i]! > 0) lastIndex = i;
  }
  if (lastIndex === -1) return weights.map(() => 0);
  let allocated = 0;
  return weights.map((rawWeight, index) => {
    const weight = Math.max(0, rawWeight);
    if (weight <= 0) return 0;
    const share =
      index === lastIndex
        ? roundMoney(effectiveBudget - allocated)
        : roundMoney((effectiveBudget * weight) / weightTotal);
    allocated = roundMoney(allocated + share);
    return Math.min(weight, Math.max(0, share));
  });
}

/**
 * Resolve every active rule against a cart and recalculate tax from the
 * effective line discount. No writes. Expiry rules are conservative: FEFO
 * must allocate the whole line from the approved source lot, otherwise the
 * rule is skipped rather than discounting units from another lot.
 */
export function quotePromotions(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    siteId: string;
    customerId: string | null;
    lines: readonly PromotionPricingLine[];
    priceIncludesTax: boolean;
    headerDiscountAmount?: number;
    nowIso?: string;
    businessDate?: string;
    timezone?: string;
  }
): PromotionCheckoutQuote {
  const headerDiscount = roundMoney(args.headerDiscountAmount ?? 0);
  if (args.lines.length === 0) {
    const total = roundMoney(-headerDiscount);
    if (total < 0) {
      promotionError('PROMOTION_STATE_INVALID', 'Discounts exceed the quoted checkout total');
    }
    const totals = { subtotal: 0, taxAmount: 0, total, promotionDiscountAmount: 0 };
    return { ...totals, lines: [], fingerprint: fingerprintQuote([], totals) };
  }

  const normalizedNow = normalizeToUtcIso(args.nowIso ?? new Date().toISOString());
  const lineInstants = args.lines.map(line =>
    line.pricedAt ? normalizeToUtcIso(line.pricedAt) : normalizedNow
  );
  const fallbackEpoch = Date.parse(normalizedNow);
  let minEpoch = fallbackEpoch;
  let maxEpoch = fallbackEpoch;
  let hasFiniteEpoch = false;
  for (const instant of lineInstants) {
    const epoch = Date.parse(instant);
    if (!Number.isFinite(epoch)) continue;
    if (!hasFiniteEpoch) {
      minEpoch = epoch;
      maxEpoch = epoch;
      hasFiniteEpoch = true;
    } else {
      if (epoch < minEpoch) minEpoch = epoch;
      if (epoch > maxEpoch) maxEpoch = epoch;
    }
  }
  const minInstant = Number.isFinite(minEpoch) ? new Date(minEpoch).toISOString() : normalizedNow;
  const maxInstant = Number.isFinite(maxEpoch) ? new Date(maxEpoch).toISOString() : normalizedNow;

  const productIds = [...new Set(args.lines.map(line => line.productId))];
  const categoryIds = [
    ...new Set(args.lines.map(line => line.categoryId).filter((id): id is string => Boolean(id))),
  ];
  const distinctCustomerIds = [
    ...new Set(
      [args.customerId, ...args.lines.map(line => line.customerId)].filter(
        (id): id is string => typeof id === 'string' && id.length > 0
      )
    ),
  ];
  const targetCondition = or(
    and(isNull(promotions.productId), isNull(promotions.categoryId)),
    ...(productIds.length > 0 ? [inArray(promotions.productId, productIds)] : []),
    ...(categoryIds.length > 0 ? [inArray(promotions.categoryId, categoryIds)] : [])
  );
  const customerCondition =
    distinctCustomerIds.length > 0
      ? or(isNull(promotions.customerId), inArray(promotions.customerId, distinctCustomerIds))
      : isNull(promotions.customerId);
  const tenant = db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, args.tenantId))
    .get();
  const tenantSettings = (tenant?.settings ?? {}) as Record<string, unknown>;
  const timezone =
    args.timezone ??
    (typeof tenantSettings.timezone === 'string' && tenantSettings.timezone.trim().length > 0
      ? tenantSettings.timezone
      : 'UTC');
  const rules = db
    .select()
    .from(promotions)
    .where(
      and(
        eq(promotions.tenantId, args.tenantId),
        eq(promotions.status, 'active'),
        or(isNull(promotions.startsAt), lte(promotions.startsAt, maxInstant)),
        or(isNull(promotions.endsAt), gt(promotions.endsAt, minInstant)),
        or(isNull(promotions.siteId), eq(promotions.siteId, args.siteId)),
        customerCondition,
        targetCondition
      )
    )
    .orderBy(desc(promotions.priority), asc(promotions.createdAt), asc(promotions.id))
    .all();
  const sortedRules = [...rules].sort(candidateSort);
  const ruleById = new Map(sortedRules.map(rule => [rule.id, rule]));
  const loadedRuleIds = new Set(sortedRules.map(rule => rule.id));

  const businessType = tenantSettings.businessType;
  const pharmacyProductIds =
    businessType === 'pharmacy'
      ? new Set(productIds)
      : productIds.length > 0 && sortedRules.some(rule => rule.source === 'expiry')
        ? new Set(
            db
              .select({ productId: pharmacyProductProfiles.productId })
              .from(pharmacyProductProfiles)
              .where(
                and(
                  eq(pharmacyProductProfiles.tenantId, args.tenantId),
                  inArray(pharmacyProductProfiles.productId, productIds)
                )
              )
              .all()
              .map(row => row.productId)
          )
        : new Set<string>();

  const lotRemainders = new Map<string, number>();
  const lotsByProduct = new Map<string, ReturnType<typeof listLotsForProduct>>();
  for (const line of args.lines) {
    if (
      line.settled ||
      !line.tracksLots ||
      line.lotAllocations ||
      lotsByProduct.has(line.productId)
    )
      continue;
    const lots = listLotsForProduct(db, {
      tenantId: args.tenantId,
      siteId: args.siteId,
      productId: line.productId,
      activeOnly: true,
    }).filter(lot => !isLotExpiredAt(lot.expiresAt, normalizedNow, args.businessDate));
    lotsByProduct.set(line.productId, lots);
    for (const lot of lots) lotRemainders.set(lot.id, lot.onHand);
  }

  const settledGrantByLine: Array<Map<string, SettledLinePromotionGrant>> = args.lines.map(line => {
    const map = new Map<string, SettledLinePromotionGrant>();
    if (line.settled) {
      for (const grant of line.settledPromotions ?? []) {
        map.set(grant.promotionId, grant);
      }
    }
    return map;
  });

  const computedBaselines = args.lines.map(line =>
    calculateTaxComponentSnapshots({
      components: line.taxComponents,
      unitPrice: line.unitPrice,
      quantity: line.quantity,
      discountPercent: normalizeRate(line.manualDiscountRate),
      priceIncludesTax: args.priceIncludesTax,
    })
  );

  const baseCandidates: PromotionRow[][] = args.lines.map(() => []);
  for (let i = 0; i < args.lines.length; i += 1) {
    const line = args.lines[i]!;
    if (line.settled) continue;
    const lineInstant = lineInstants[i]!;
    const lineCustomerId = line.customerId !== undefined ? line.customerId : args.customerId;
    const frozenLot =
      line.lotAllocations?.length === 1 &&
      line.lotAllocations[0]!.sellable &&
      line.lotAllocations[0]!.quantity + 1e-9 >= line.normalizedQuantity
        ? line.lotAllocations[0]!
        : null;
    const fefoLots = line.lotAllocations ? [] : (lotsByProduct.get(line.productId) ?? []);
    const firstFefoLot = fefoLots.find(lot => (lotRemainders.get(lot.id) ?? 0) > 1e-9) ?? null;
    const qualifyingLotId = frozenLot?.lotId ?? firstFefoLot?.id ?? null;
    const firstLotCoversLine =
      frozenLot !== null ||
      (firstFefoLot !== null &&
        (lotRemainders.get(firstFefoLot.id) ?? 0) + 1e-9 >= line.normalizedQuantity);

    const manualRate = normalizeRate(line.manualDiscountRate);
    const payableBase =
      line.frozenDraftTotals !== undefined
        ? line.frozenDraftTotals.lineTotal
        : computedBaselines[i]!.lineTotal;
    const isPayableLine =
      line.quantity > 0 && line.unitPrice > 0 && manualRate < 100 && payableBase > 0;

    // Exclude complimentary/zero-payable lines from promotion pools so they
    // neither steal cheapest-unit NxM slots nor satisfy minQuantity thresholds.
    baseCandidates[i] = isPayableLine
      ? sortedRules.filter(rule => {
          if (!isRuleActiveAt(rule, lineInstant, timezone)) return false;
          if (rule.customerId && rule.customerId !== lineCustomerId) return false;
          if (rule.productId && rule.productId !== line.productId) return false;
          if (rule.categoryId && rule.categoryId !== line.categoryId) return false;
          if (rule.ruleKind === 'nxm') {
            if (!rule.buyQuantity || !rule.payQuantity || rule.buyQuantity <= rule.payQuantity) {
              return false;
            }
          }
          if (
            rule.ruleKind === 'fixed_amount' &&
            !(rule.discountAmount && rule.discountAmount > 0)
          ) {
            return false;
          }
          if (rule.source === 'expiry') {
            if (pharmacyProductIds.has(line.productId)) return false;
            if (!line.tracksLots || !rule.sourceLotId) return false;
            if (!firstLotCoversLine || qualifyingLotId !== rule.sourceLotId) return false;
          }
          return true;
        })
      : [];

    // Advance the same virtual FEFO cursor the sale transaction will use so a
    // second line cannot reuse one lot's promotional stock.
    if (line.lotAllocations) continue;
    let remaining = line.normalizedQuantity;
    for (const lot of fefoLots) {
      if (remaining <= 1e-9) break;
      const available = lotRemainders.get(lot.id) ?? 0;
      if (available <= 1e-9) continue;
      const take = Math.min(available, remaining);
      lotRemainders.set(lot.id, available - take);
      remaining -= take;
    }
  }

  const rulePoolMeetsThreshold = (rule: PromotionRow, qty: number): boolean => {
    if (qty + 1e-9 < rule.minQuantity) return false;
    if (rule.ruleKind === 'nxm') {
      if (!rule.buyQuantity || Math.floor(qty + 1e-9) < rule.buyQuantity) return false;
    }
    return true;
  };

  // Fixed-point selection: disqualify one highest-ranked failing (rule, poolKey)
  // per iteration so a failing higher-priority rule never drops a valid fallback.
  const disqualified = new Set<string>();
  const selectedByLine: PromotionRow[][] = args.lines.map(() => []);
  const maxIterations = Math.max(2, sortedRules.length * args.lines.length + 2);
  for (let iteration = 0; iteration < maxIterations; iteration += 1) {
    const candidatePoolQty = new Map<string, number>();
    for (let i = 0; i < args.lines.length; i += 1) {
      const line = args.lines[i]!;
      if (line.settled) {
        const grants = settledGrantByLine[i]!;
        for (const rule of sortedRules) {
          if (!grants.has(rule.id)) continue;
          const key = `${rule.id}::${poolKeyFor(rule, line)}`;
          if (!disqualified.has(key)) {
            candidatePoolQty.set(key, (candidatePoolQty.get(key) ?? 0) + line.quantity);
          }
        }
      } else {
        for (const rule of baseCandidates[i]!) {
          const key = `${rule.id}::${poolKeyFor(rule, line)}`;
          if (!disqualified.has(key)) {
            candidatePoolQty.set(key, (candidatePoolQty.get(key) ?? 0) + line.quantity);
          }
        }
      }
    }
    for (const [key, qty] of candidatePoolQty.entries()) {
      const ruleId = key.slice(0, key.indexOf('::'));
      const rule = ruleById.get(ruleId);
      if (rule && !rulePoolMeetsThreshold(rule, qty)) {
        disqualified.add(key);
      }
    }

    for (let i = 0; i < args.lines.length; i += 1) {
      const line = args.lines[i]!;
      if (line.settled) {
        selectedByLine[i] = [];
        continue;
      }
      const eligible = baseCandidates[i]!.filter(
        rule => !disqualified.has(`${rule.id}::${poolKeyFor(rule, line)}`)
      );
      selectedByLine[i] = selectCombination(eligible);
    }

    const selectedPoolQty = new Map<string, number>();
    const openSelectedKeys = new Set<string>();
    for (let i = 0; i < args.lines.length; i += 1) {
      const line = args.lines[i]!;
      if (line.settled) {
        const grants = settledGrantByLine[i]!;
        for (const rule of sortedRules) {
          if (!grants.has(rule.id)) continue;
          const key = `${rule.id}::${poolKeyFor(rule, line)}`;
          selectedPoolQty.set(key, (selectedPoolQty.get(key) ?? 0) + line.quantity);
        }
      } else {
        for (const rule of selectedByLine[i]!) {
          const key = `${rule.id}::${poolKeyFor(rule, line)}`;
          openSelectedKeys.add(key);
          selectedPoolQty.set(key, (selectedPoolQty.get(key) ?? 0) + line.quantity);
        }
      }
    }

    const failing: Array<{ key: string; rule: PromotionRow; poolKey: string }> = [];
    for (const key of openSelectedKeys) {
      const sep = key.indexOf('::');
      const ruleId = key.slice(0, sep);
      const poolKey = key.slice(sep + 2);
      const rule = ruleById.get(ruleId);
      if (!rule) continue;
      if (!rulePoolMeetsThreshold(rule, selectedPoolQty.get(key) ?? 0)) {
        failing.push({ key, rule, poolKey });
      }
    }
    if (failing.length === 0) break;
    failing.sort(
      (a, b) =>
        candidateSort(a.rule, b.rule) ||
        (a.poolKey < b.poolKey ? -1 : a.poolKey > b.poolKey ? 1 : 0)
    );
    disqualified.add(failing[0]!.key);
  }

  type OpenLineState = {
    settled: false;
    selectedIds: Set<string>;
    usesExactTargetTotal: boolean;
    effectiveDiscountRate: number;
    before: {
      lineBase: number;
      lineTax: number;
      lineTotal: number;
      components: TaxComponentSnapshot[];
    };
    applications: AppliedPromotionSnapshot[];
  };
  type SettledLineState = {
    settled: true;
    effectiveDiscountRate: number;
    beforeTotal: number;
  };
  type LineState = OpenLineState | SettledLineState;

  const lineStates: LineState[] = args.lines.map((line, idx) => {
    const manualRate = normalizeRate(line.manualDiscountRate);
    const computedBaseline = computedBaselines[idx]!;
    if (line.settled) {
      let virtualTotal =
        line.settledPrePromoTotal !== undefined
          ? roundMoney(line.settledPrePromoTotal)
          : computedBaseline.lineTotal;
      let effectiveDiscountRate = manualRate;
      for (const grant of line.settledPromotions ?? []) {
        if (!loadedRuleIds.has(grant.promotionId)) {
          const prevTotal = virtualTotal;
          virtualTotal = roundMoney(Math.max(0, prevTotal - grant.discountAmount));
          if (prevTotal > 0 && grant.discountAmount > 0) {
            const impliedPct = Math.min(100, (grant.discountAmount / prevTotal) * 100);
            effectiveDiscountRate = normalizeRate(
              100 - ((100 - effectiveDiscountRate) * (100 - impliedPct)) / 100
            );
          }
        }
      }
      return {
        settled: true,
        effectiveDiscountRate,
        beforeTotal: virtualTotal,
      };
    }

    const selected = selectedByLine[idx]!;
    const hasSplitResidue = Boolean(
      line.frozenDraftTotals && line.frozenDraftTotals.lineTotal !== computedBaseline.lineTotal
    );
    const before =
      (selected.length === 0 || hasSplitResidue) && line.frozenDraftTotals
        ? line.frozenDraftTotals
        : computedBaseline;
    return {
      settled: false,
      selectedIds: new Set(selected.map(rule => rule.id)),
      usesExactTargetTotal: hasSplitResidue,
      effectiveDiscountRate: manualRate,
      before,
      applications: [],
    };
  });

  const allocatePoolShares = (
    rawBudget: number,
    memberIndices: readonly number[],
    ruleId: string
  ): Map<number, number> => {
    const shares = new Map<number, number>();
    const allWeights = memberIndices.map(idx => {
      const state = lineStates[idx]!;
      return Math.max(0, state.settled ? state.beforeTotal : state.before.lineTotal);
    });
    const canonical = allocateProportional(rawBudget, allWeights);
    let alreadyGranted = 0;
    let settledCanonical = 0;
    const openIndices: number[] = [];
    const openWeights: number[] = [];
    for (let m = 0; m < memberIndices.length; m += 1) {
      const idx = memberIndices[m]!;
      const state = lineStates[idx]!;
      if (state.settled) {
        const grant = settledGrantByLine[idx]!.get(ruleId);
        alreadyGranted = roundMoney(alreadyGranted + (grant?.discountAmount ?? 0));
        settledCanonical = roundMoney(settledCanonical + canonical[m]!);
      } else {
        openIndices.push(idx);
        openWeights.push(allWeights[m]!);
      }
    }
    if (openIndices.length === 0) return shares;
    if (roundMoney(alreadyGranted - settledCanonical) === 0) {
      for (let m = 0; m < memberIndices.length; m += 1) {
        const idx = memberIndices[m]!;
        if (!lineStates[idx]!.settled) {
          shares.set(idx, canonical[m]!);
        }
      }
      return shares;
    }
    const remainingBudget = roundMoney(Math.max(0, rawBudget - alreadyGranted));
    const openAllocated = allocateProportional(remainingBudget, openWeights);
    for (let k = 0; k < openIndices.length; k += 1) {
      shares.set(openIndices[k]!, openAllocated[k]!);
    }
    return shares;
  };

  const applyRuleToOpenLine = (
    idx: number,
    rule: PromotionRow,
    ruleRatePct: number,
    exactTargetOff?: number
  ) => {
    const line = args.lines[idx]!;
    const state = lineStates[idx]!;
    if (state.settled) return;
    const nextRate = normalizeRate(
      100 - ((100 - state.effectiveDiscountRate) * (100 - ruleRatePct)) / 100
    );
    const useExactTarget = state.usesExactTargetTotal || exactTargetOff !== undefined;
    const after = useExactTarget
      ? scaleLineToTargetTotal(
          line.taxComponents,
          exactTargetOff !== undefined
            ? roundMoney(Math.max(0, state.before.lineTotal - exactTargetOff))
            : roundMoney((state.before.lineTotal * (100 - ruleRatePct)) / 100)
        )
      : calculateTaxComponentSnapshots({
          components: line.taxComponents,
          unitPrice: line.unitPrice,
          quantity: line.quantity,
          discountPercent: nextRate,
          priceIncludesTax: args.priceIncludesTax,
        });
    if (exactTargetOff !== undefined) {
      state.usesExactTargetTotal = true;
    }
    const discountAmount = roundMoney(Math.max(0, state.before.lineTotal - after.lineTotal));
    if (discountAmount > 0) {
      const snapshotPct =
        rule.ruleKind === 'percentage'
          ? rule.discountPct
          : Math.min(100, Math.max(0.01, roundMoney(ruleRatePct)));
      state.applications.push({
        promotionId: rule.id,
        promotionVersion: rule.version,
        name: rule.name,
        discountPct: snapshotPct,
        discountAmount,
        priority: rule.priority,
        combinable: rule.combinable,
        position: state.applications.length,
        source: rule.source,
        sourceLotId: rule.sourceLotId,
      });
    }
    state.effectiveDiscountRate = nextRate;
    state.before = after;
  };

  for (const rule of sortedRules) {
    const memberIndices: number[] = [];
    for (let idx = 0; idx < args.lines.length; idx += 1) {
      const state = lineStates[idx]!;
      if (state.settled) {
        if (settledGrantByLine[idx]!.has(rule.id)) memberIndices.push(idx);
      } else if (state.selectedIds.has(rule.id)) {
        memberIndices.push(idx);
      }
    }
    if (memberIndices.length === 0) continue;

    if (rule.ruleKind === 'percentage') {
      for (const idx of memberIndices) {
        if (!lineStates[idx]!.settled) {
          applyRuleToOpenLine(idx, rule, rule.discountPct);
        }
      }
    } else if (rule.ruleKind === 'fixed_amount' && rule.discountAmount) {
      const shares = allocatePoolShares(roundMoney(rule.discountAmount), memberIndices, rule.id);
      for (const idx of memberIndices) {
        const state = lineStates[idx]!;
        if (state.settled || state.before.lineTotal <= 0) continue;
        const share = shares.get(idx) ?? 0;
        const targetOff = Math.min(state.before.lineTotal, share);
        if (targetOff <= 0) continue;
        const ruleRatePct = (targetOff / state.before.lineTotal) * 100;
        applyRuleToOpenLine(idx, rule, ruleRatePct, targetOff);
      }
    } else if (rule.ruleKind === 'nxm' && rule.buyQuantity && rule.payQuantity) {
      const groups = new Map<string, number[]>();
      for (const idx of memberIndices) {
        const pk = poolKeyFor(rule, args.lines[idx]!);
        const list = groups.get(pk) ?? [];
        list.push(idx);
        groups.set(pk, list);
      }
      for (const groupIndices of groups.values()) {
        const poolQty = groupIndices.reduce((sum, idx) => sum + args.lines[idx]!.quantity, 0);
        const cycles = Math.floor((poolQty + 1e-9) / rule.buyQuantity);
        const freeUnits = cycles * (rule.buyQuantity - rule.payQuantity);
        if (freeUnits <= 0) continue;

        if (groupIndices.length === 1 && !lineStates[groupIndices[0]!]!.settled) {
          const idx = groupIndices[0]!;
          const line = args.lines[idx]!;
          if (line.quantity <= 0) continue;
          const ruleRatePct = (freeUnits / line.quantity) * 100;
          applyRuleToOpenLine(idx, rule, ruleRatePct);
          continue;
        }

        const unitEntries = groupIndices.map(idx => {
          const line = args.lines[idx]!;
          const state = lineStates[idx]!;
          const netUnit = line.unitPrice * (1 - state.effectiveDiscountRate / 100);
          const totalTaxRate = args.priceIncludesTax
            ? 0
            : line.taxComponents.reduce((sum, component) => sum + component.taxRate, 0);
          return {
            idx,
            qty: line.quantity,
            unitPrice: netUnit * (1 + totalTaxRate / 100),
          };
        });
        unitEntries.sort((a, b) => a.unitPrice - b.unitPrice || a.idx - b.idx);
        let remainingFree = freeUnits;
        let rawPoolDiscount = 0;
        for (const entry of unitEntries) {
          if (remainingFree <= 1e-9) break;
          const take = Math.min(remainingFree, entry.qty);
          rawPoolDiscount += take * entry.unitPrice;
          remainingFree -= take;
        }
        const totalPoolDiscount = roundMoney(rawPoolDiscount);
        if (totalPoolDiscount <= 0) continue;

        const shares = allocatePoolShares(totalPoolDiscount, groupIndices, rule.id);
        for (const idx of groupIndices) {
          const state = lineStates[idx]!;
          if (state.settled || state.before.lineTotal <= 0) continue;
          const share = shares.get(idx) ?? 0;
          const targetOff = Math.min(state.before.lineTotal, share);
          if (targetOff <= 0) continue;
          const ruleRatePct = (targetOff / state.before.lineTotal) * 100;
          applyRuleToOpenLine(idx, rule, ruleRatePct, targetOff);
        }
      }
    }

    // Advance settled lines' virtual totals so downstream combinable rules see exact bases.
    for (const idx of memberIndices) {
      const state = lineStates[idx]!;
      if (!state.settled) continue;
      const grant = settledGrantByLine[idx]!.get(rule.id);
      if (!grant) continue;
      const prevTotal = state.beforeTotal;
      state.beforeTotal = roundMoney(Math.max(0, prevTotal - grant.discountAmount));
      if (prevTotal > 0 && grant.discountAmount > 0) {
        const impliedPct = Math.min(100, (grant.discountAmount / prevTotal) * 100);
        state.effectiveDiscountRate = normalizeRate(
          100 - ((100 - state.effectiveDiscountRate) * (100 - impliedPct)) / 100
        );
      }
    }
  }

  let subtotal = 0;
  let taxAmount = 0;
  let promotionDiscountAmount = 0;
  const pricedLines: PromotionPricedLine[] = [];
  for (let idx = 0; idx < args.lines.length; idx += 1) {
    const line = args.lines[idx]!;
    const state = lineStates[idx]!;
    if (state.settled || line.includeInOutput === false) continue;
    subtotal = roundMoney(subtotal + state.before.lineBase);
    taxAmount = roundMoney(taxAmount + state.before.lineTax);
    const linePromotionDiscount = state.applications.reduce(
      (sum, promotion) => roundMoney(sum + promotion.discountAmount),
      0
    );
    promotionDiscountAmount = roundMoney(promotionDiscountAmount + linePromotionDiscount);
    pricedLines.push({
      lineKey: line.lineKey,
      productId: line.productId,
      manualDiscountRate: normalizeRate(line.manualDiscountRate),
      effectiveDiscountRate: state.effectiveDiscountRate,
      lineBase: state.before.lineBase,
      lineTax: state.before.lineTax,
      lineTotal: state.before.lineTotal,
      taxComponents: state.before.components,
      promotionDiscountAmount: linePromotionDiscount,
      promotions: state.applications,
    });
  }
  const total = roundMoney(subtotal + taxAmount - headerDiscount);
  if (total < 0) {
    promotionError('PROMOTION_STATE_INVALID', 'Discounts exceed the quoted checkout total');
  }
  const totals = { subtotal, taxAmount, total, promotionDiscountAmount };
  return { ...totals, lines: pricedLines, fingerprint: fingerprintQuote(pricedLines, totals) };
}

export function assertPromotionQuoteFingerprint(
  quoted: PromotionCheckoutQuote,
  supplied: string | undefined
): void {
  if (!supplied || quoted.fingerprint !== supplied) {
    promotionError('PROMOTION_QUOTE_STALE', 'Promotion quote changed; refresh checkout', {
      expectedFingerprint: quoted.fingerprint,
    });
  }
}

/** Freeze exactly what checkout applied; callers invoke this in the sale tx. */
export function persistSaleItemPromotionSnapshots(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    saleItemId: string;
    promotions: readonly AppliedPromotionSnapshot[];
    createdAt: string;
    sync?: PromotionSyncContext | undefined;
  }
): { snapshotIds: string[]; outboxIds: string[] } {
  const snapshotIds: string[] = [];
  const outboxIds: string[] = [];
  for (const promotion of args.promotions) {
    const id = nanoid();
    tx.insert(saleItemPromotions)
      .values({
        id,
        tenantId: args.tenantId,
        saleItemId: args.saleItemId,
        promotionId: promotion.promotionId,
        promotionVersion: promotion.promotionVersion,
        nameSnapshot: promotion.name,
        discountPct: promotion.discountPct,
        discountAmount: roundMoney(promotion.discountAmount),
        priority: promotion.priority,
        combinable: promotion.combinable,
        position: promotion.position,
        source: promotion.source,
        sourceLotId: promotion.sourceLotId,
        createdAt: args.createdAt,
      })
      .run();
    snapshotIds.push(id);
    const row = tx
      .select()
      .from(saleItemPromotions)
      .where(and(eq(saleItemPromotions.tenantId, args.tenantId), eq(saleItemPromotions.id, id)))
      .get();
    if (!row) {
      promotionError('PROMOTION_STATE_INVALID', 'Promotion snapshot was not persisted');
    }
    outboxIds.push(
      enqueueSyncInTransaction(
        {
          db: tx,
          tenantId: args.tenantId,
          envelope: args.sync?.envelope ?? null,
          deviceId: args.sync?.deviceId ?? null,
        },
        {
          entityType: 'sale_item_promotions',
          entityId: id,
          operation: 'create',
          data: { ...row },
        }
      ).id
    );
  }
  return { snapshotIds, outboxIds };
}
