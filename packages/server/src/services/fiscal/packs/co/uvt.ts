/**
 * Parameterized annual UVT (Unidad de Valor Tributario) schedule for Colombia (DIAN)
 * and audited per-tenant annual overrides for provisional years.
 */
import { TRPCError } from '@trpc/server';
import { and, eq } from 'drizzle-orm';
import { z } from 'zod';
import type { DatabaseInstance } from '../../../../db/index.js';
import { countryCatalog, tenantLocaleSettings, tenants, users } from '../../../../db/schema.js';
import { LOCALE_FALLBACK } from '../../../tenant-locale.js';
import { writeAuditLog } from '../../../audit-logs.js';

export type CoUvtBuiltInStatus = 'official' | 'provisional_pending_resolution';
export type CoUvtResolvedStatus =
  'official' | 'provisional_pending_resolution' | 'tenant_confirmed';

export interface CoUvtScheduleEntry {
  readonly year: number;
  readonly valueCop: number;
  readonly effectiveFrom: string;
  readonly effectiveUntil: string;
  readonly status: CoUvtBuiltInStatus;
  readonly resolutionRef: string;
  readonly variationPercent: number | null;
}

export interface CoUvtAnnualOverride {
  year: number;
  valueCop: number;
  resolutionNote: string;
  updatedAt: string;
  updatedByUserId: string;
}

export interface ResolvedCoUvtEntry {
  year: number;
  valueCop: number;
  builtInValueCop: number;
  effectiveFrom: string;
  effectiveUntil: string;
  status: CoUvtResolvedStatus;
  resolutionRef: string;
  variationPercent: number | null;
  canOverride: boolean;
  override: CoUvtAnnualOverride | null;
}

export const CO_UVT_MIN_COP = 20_000;
export const CO_UVT_MAX_COP = 500_000;

/**
 * Built-in annual UVT table for Colombia. Provisional years carry the official
 * DIAN draft resolution value and accept an audited administrator confirmation
 * once the final resolution is published, avoiding an emergency deploy.
 */
export const CO_UVT_SCHEDULE: readonly CoUvtScheduleEntry[] = [
  {
    year: 2025,
    valueCop: 49_799,
    effectiveFrom: '2025-01-01',
    effectiveUntil: '2025-12-31',
    status: 'official',
    resolutionRef: 'Res. DIAN 000193 del 4 dic 2024',
    variationPercent: 5.81,
  },
  {
    year: 2026,
    valueCop: 52_374,
    effectiveFrom: '2026-01-01',
    effectiveUntil: '2026-12-31',
    status: 'official',
    resolutionRef: 'Res. DIAN 000238 del 15 dic 2025',
    variationPercent: 5.17,
  },
  {
    year: 2027,
    valueCop: 55_673,
    effectiveFrom: '2027-01-01',
    effectiveUntil: '2027-12-31',
    status: 'provisional_pending_resolution',
    resolutionRef: 'Proyecto Res. DIAN UVT 2027 (25 nov 2026)',
    variationPercent: 6.3,
  },
] as const;

export const CO_UVT_OVERRIDE_ALLOWED_YEARS: ReadonlySet<number> = new Set(
  CO_UVT_SCHEDULE.filter(entry => entry.status === 'provisional_pending_resolution').map(
    entry => entry.year
  )
);

const coUvtOverrideEntrySchema = z.object({
  year: z.number().int().min(2025).max(2099),
  valueCop: z.number().int().min(CO_UVT_MIN_COP).max(CO_UVT_MAX_COP),
  resolutionNote: z.string().trim().min(5).max(300),
  updatedAt: z.string().min(1),
  updatedByUserId: z.string().min(1),
});

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/**
 * Extracts validated per-tenant annual UVT overrides from `tenants.settings.fiscal.co.uvtAnnualOverrides`.
 * Malformed or disallowed years are ignored fail-safely so reads never throw.
 */
export function readCoUvtAnnualOverrides(
  tenantSettings: Record<string, unknown> | null | undefined
): Record<string, CoUvtAnnualOverride> {
  if (!isPlainRecord(tenantSettings)) return {};
  const fiscal = isPlainRecord(tenantSettings.fiscal) ? tenantSettings.fiscal : null;
  const co = fiscal && isPlainRecord(fiscal.co) ? fiscal.co : null;
  const raw = co && isPlainRecord(co.uvtAnnualOverrides) ? co.uvtAnnualOverrides : null;
  if (!raw) return {};

  const result: Record<string, CoUvtAnnualOverride> = {};
  for (const [key, value] of Object.entries(raw)) {
    if (!/^\d{4}$/.test(key)) continue;
    const parsed = coUvtOverrideEntrySchema.safeParse(value);
    if (
      parsed.success &&
      String(parsed.data.year) === key &&
      CO_UVT_OVERRIDE_ALLOWED_YEARS.has(parsed.data.year)
    ) {
      result[key] = parsed.data;
    }
  }
  return result;
}

/**
 * Immutable merge of a single annual UVT override into `tenants.settings.fiscal.co.uvtAnnualOverrides`.
 */
export function mergeCoUvtAnnualOverrideIntoTenantSettings(
  existing: Record<string, unknown> | null | undefined,
  override: CoUvtAnnualOverride
): Record<string, unknown> {
  const base = isPlainRecord(existing) ? { ...existing } : {};
  const fiscalBranch = isPlainRecord(base.fiscal) ? { ...base.fiscal } : {};
  const coBranch = isPlainRecord(fiscalBranch.co) ? { ...fiscalBranch.co } : {};
  const currentOverrides = isPlainRecord(coBranch.uvtAnnualOverrides)
    ? { ...coBranch.uvtAnnualOverrides }
    : {};

  currentOverrides[String(override.year)] = override;
  coBranch.uvtAnnualOverrides = currentOverrides;
  fiscalBranch.co = coBranch;
  base.fiscal = fiscalBranch;
  return base;
}

function toResolvedEntry(
  entry: CoUvtScheduleEntry,
  overrides: Record<string, CoUvtAnnualOverride>
): ResolvedCoUvtEntry {
  const canOverride = CO_UVT_OVERRIDE_ALLOWED_YEARS.has(entry.year);
  const override = canOverride ? (overrides[String(entry.year)] ?? null) : null;

  return {
    year: entry.year,
    valueCop: override ? override.valueCop : entry.valueCop,
    builtInValueCop: entry.valueCop,
    effectiveFrom: entry.effectiveFrom,
    effectiveUntil: entry.effectiveUntil,
    status: override ? 'tenant_confirmed' : entry.status,
    resolutionRef: override ? override.resolutionNote : entry.resolutionRef,
    variationPercent: entry.variationPercent,
    canOverride,
    override,
  };
}

/** Returns every annual UVT entry ordered ascending by year, merged with any tenant overrides. */
export function listColombiaUvtSchedule(
  overrides: Record<string, CoUvtAnnualOverride> = {}
): ResolvedCoUvtEntry[] {
  return CO_UVT_SCHEDULE.map(entry => toResolvedEntry(entry, overrides));
}

function extractYear(dateOrYear: number | string): number {
  if (typeof dateOrYear === 'number') {
    if (!Number.isInteger(dateOrYear)) {
      throw new Error(`CO_UVT_INVALID_YEAR: expected integer year, got ${dateOrYear}`);
    }
    return dateOrYear;
  }
  const match = /^(\d{4})-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12]\d|3[01])(?:$|T|\s)/.exec(
    dateOrYear.trim()
  );
  if (!match) {
    throw new Error(`CO_UVT_INVALID_DATE: expected ISO date YYYY-MM-DD, got "${dateOrYear}"`);
  }
  return Number(match[1]);
}

/**
 * Resolves the UVT entry for a calendar year or ISO business date.
 * Fails closed when the requested year has no registered schedule entry.
 */
export function resolveColombiaUvt(
  dateOrYear: number | string,
  overrides: Record<string, CoUvtAnnualOverride> = {}
): ResolvedCoUvtEntry {
  const year = extractYear(dateOrYear);
  const entry = CO_UVT_SCHEDULE.find(candidate => candidate.year === year);
  if (!entry) {
    const supported = CO_UVT_SCHEDULE.map(item => item.year).join(', ');
    throw new Error(`CO_UVT_YEAR_UNAVAILABLE: no UVT entry registered for ${year} (${supported})`);
  }
  return toResolvedEntry(entry, overrides);
}

/**
 * Ensures the built-in UVT schedule stays ahead of `todayIso` by at least
 * `minDaysAhead` days so CI catches an approaching annual gap early.
 */
export function assertColombiaUvtHorizon(todayIso: string, minDaysAhead = 30): void {
  const todayMatch = /^(\d{4})-(\d{2})-(\d{2})/.exec(todayIso.trim());
  if (!todayMatch) {
    throw new Error(`CO_UVT_INVALID_DATE: expected ISO date, got "${todayIso}"`);
  }
  const latest = CO_UVT_SCHEDULE[CO_UVT_SCHEDULE.length - 1];
  if (!latest) {
    throw new Error('CO_UVT_HORIZON_EXPIRED: schedule is empty');
  }
  const todayMs = Date.UTC(Number(todayMatch[1]), Number(todayMatch[2]) - 1, Number(todayMatch[3]));
  const [endY, endM, endD] = latest.effectiveUntil.split('-').map(Number);
  const coverageEndMs = Date.UTC(endY!, endM! - 1, endD!);
  const daysRemaining = Math.floor((coverageEndMs - todayMs) / 86_400_000);
  if (daysRemaining < minDaysAhead) {
    throw new Error(
      `CO_UVT_HORIZON_EXPIRED: built-in UVT coverage ends ${latest.effectiveUntil} (${daysRemaining} days ahead of ${todayIso}; minimum ${minDaysAhead})`
    );
  }
}

export function setTenantCoUvtAnnualOverride(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    actorId: string;
    year: number;
    valueCop: number;
    resolutionNote: string;
    nowIso?: string;
  }
): { override: CoUvtAnnualOverride; schedule: ResolvedCoUvtEntry[] } {
  const now = args.nowIso ?? new Date().toISOString();
  const entry = coUvtOverrideEntrySchema.parse({
    year: args.year,
    valueCop: args.valueCop,
    resolutionNote: args.resolutionNote,
    updatedAt: now,
    updatedByUserId: args.actorId,
  });

  if (!CO_UVT_OVERRIDE_ALLOWED_YEARS.has(entry.year)) {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: `Annual UVT overrides are only supported for provisional years (got ${entry.year})`,
    });
  }

  let nextOverrides: Record<string, CoUvtAnnualOverride> = {};

  db.transaction(
    tx => {
      const actor = tx
        .select({ id: users.id, role: users.role, isActive: users.isActive })
        .from(users)
        .where(and(eq(users.id, args.actorId), eq(users.tenantId, args.tenantId)))
        .get();
      if (!actor || !actor.isActive || actor.role !== 'admin') {
        throw new TRPCError({
          code: 'FORBIDDEN',
          message: 'Only an active administrator can confirm annual UVT values',
        });
      }

      const tenant = tx
        .select({ settings: tenants.settings })
        .from(tenants)
        .where(and(eq(tenants.id, args.tenantId), eq(tenants.isActive, true)))
        .get();
      if (!tenant) {
        throw new TRPCError({ code: 'NOT_FOUND', message: 'Tenant not found' });
      }

      const localeRow = tx
        .select({
          countryCode: tenantLocaleSettings.countryCode,
          defaultTimezone: countryCatalog.defaultTimezone,
        })
        .from(tenantLocaleSettings)
        .leftJoin(countryCatalog, eq(countryCatalog.code, tenantLocaleSettings.countryCode))
        .where(eq(tenantLocaleSettings.tenantId, args.tenantId))
        .get();
      const effectiveCountryCode = localeRow?.defaultTimezone
        ? localeRow.countryCode
        : LOCALE_FALLBACK.countryCode;
      if (effectiveCountryCode !== 'CO') {
        throw new TRPCError({
          code: 'BAD_REQUEST',
          message: 'Annual UVT schedule is only available for Colombia tenants',
        });
      }

      const existingSettings = (tenant.settings ?? {}) as Record<string, unknown>;
      const currentOverrides = readCoUvtAnnualOverrides(existingSettings);
      const before = currentOverrides[String(entry.year)] ?? null;
      const nextSettings = mergeCoUvtAnnualOverrideIntoTenantSettings(existingSettings, entry);

      tx.update(tenants)
        .set({ settings: nextSettings, updatedAt: now })
        .where(eq(tenants.id, args.tenantId))
        .run();

      writeAuditLog({
        tx,
        tenantId: args.tenantId,
        actorId: args.actorId,
        action: 'fiscal_co.uvt_override.updated',
        resourceType: 'tenant',
        resourceId: args.tenantId,
        before: before
          ? {
              year: before.year,
              valueCop: before.valueCop,
              resolutionNote: before.resolutionNote,
            }
          : null,
        after: {
          year: entry.year,
          valueCop: entry.valueCop,
          resolutionNote: entry.resolutionNote,
        },
        metadata: {
          countryCode: 'CO',
          year: entry.year,
          valueCop: entry.valueCop,
          resolutionNote: entry.resolutionNote,
        },
        createdAt: now,
      });

      nextOverrides = readCoUvtAnnualOverrides(nextSettings);
    },
    { behavior: 'immediate' }
  );

  return {
    override: entry,
    schedule: listColombiaUvtSchedule(nextOverrides),
  };
}
