/** Audited per-tenant annual payroll parameter overrides (SMMLV and transport assistance). */
import { TRPCError } from '@trpc/server';
import { and, eq, like } from 'drizzle-orm';
import { z } from 'zod';
import type { DatabaseInstance } from '../../db/index.js';
import {
  payrollPeriods,
  payrollRuns,
  tenants,
  users,
  type PayrollAnnualParameterOverride,
} from '../../db/schema.js';
import { denyPayroll } from '../../application/payroll/errors.js';
import { writeAuditLog } from '../audit-logs.js';
import { PROVISIONAL_OVERRIDE_ALLOWED_YEARS } from './policy.js';

const overrideEntrySchema = z.object({
  year: z.number().int().min(2027).max(2099),
  minimumMonthlyWage: z.number().int().min(1_000_000).max(10_000_000),
  transportAssistance: z.number().int().min(0).max(5_000_000),
  note: z.string().trim().min(5).max(300),
  updatedAt: z.string().min(1),
  updatedByUserId: z.string().min(1),
});

export function readTenantPayrollAnnualOverrides(
  db: DatabaseInstance,
  tenantId: string
): Record<string, PayrollAnnualParameterOverride> {
  const row = db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  const settings = (row?.settings ?? {}) as Record<string, unknown>;
  const raw = settings.payrollAnnualOverrides;
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return {};
  }
  const result: Record<string, PayrollAnnualParameterOverride> = {};
  for (const [key, value] of Object.entries(raw as Record<string, unknown>)) {
    if (!/^\d{4}$/.test(key)) continue;
    const parsed = overrideEntrySchema.safeParse(value);
    if (
      parsed.success &&
      String(parsed.data.year) === key &&
      PROVISIONAL_OVERRIDE_ALLOWED_YEARS.has(parsed.data.year)
    ) {
      result[key] = parsed.data;
    }
  }
  return result;
}

export function setTenantPayrollAnnualOverride(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    actorId: string;
    year: number;
    minimumMonthlyWage: number;
    transportAssistance: number;
    note: string;
    nowIso?: string;
    operationId?: string | null;
    /** Commits the critical command's result in the same transaction as the override. */
    completeInTransaction?: (tx: DatabaseInstance, result: unknown) => void;
  }
): PayrollAnnualParameterOverride {
  const now = args.nowIso ?? new Date().toISOString();
  const entry = overrideEntrySchema.parse({
    year: args.year,
    minimumMonthlyWage: args.minimumMonthlyWage,
    transportAssistance: args.transportAssistance,
    note: args.note,
    updatedAt: now,
    updatedByUserId: args.actorId,
  });
  if (!PROVISIONAL_OVERRIDE_ALLOWED_YEARS.has(entry.year)) {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: `Annual payroll parameter overrides are only supported for provisional policy years (got ${entry.year})`,
    });
  }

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
          message: 'Only an active administrator can confirm annual payroll parameters',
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
      // Refuse mutating annual parameters while a regular run for that year is
      // already in `reviewed` status waiting for approval, preventing a deadlock.
      const reviewedRun = tx
        .select({ id: payrollRuns.id })
        .from(payrollRuns)
        .innerJoin(payrollPeriods, eq(payrollRuns.periodId, payrollPeriods.id))
        .where(
          and(
            eq(payrollRuns.tenantId, args.tenantId),
            eq(payrollRuns.kind, 'regular'),
            eq(payrollRuns.status, 'reviewed'),
            like(payrollPeriods.fromDate, `${entry.year}-%`)
          )
        )
        .get();
      if (reviewedRun) {
        denyPayroll('state');
      }
      const existingSettings = (tenant.settings ?? {}) as Record<string, unknown>;
      const rawOverrides =
        existingSettings.payrollAnnualOverrides &&
        typeof existingSettings.payrollAnnualOverrides === 'object' &&
        !Array.isArray(existingSettings.payrollAnnualOverrides)
          ? (existingSettings.payrollAnnualOverrides as Record<string, unknown>)
          : {};
      const currentOverrides = readTenantPayrollAnnualOverrides(tx, args.tenantId);
      const yearKey = String(entry.year);
      const before = currentOverrides[yearKey] ?? null;
      const nextOverrides: Record<string, unknown> = {
        ...rawOverrides,
        [yearKey]: entry,
      };
      tx.update(tenants)
        .set({
          settings: {
            ...existingSettings,
            payrollAnnualOverrides: nextOverrides,
          },
          updatedAt: now,
        })
        .where(eq(tenants.id, args.tenantId))
        .run();

      writeAuditLog({
        tx,
        tenantId: args.tenantId,
        actorId: args.actorId,
        operationId: args.operationId ?? null,
        action: 'payroll_policy.annual_override.updated',
        resourceType: 'tenant',
        resourceId: args.tenantId,
        before: before
          ? {
              year: before.year,
              minimumMonthlyWage: before.minimumMonthlyWage,
              transportAssistance: before.transportAssistance,
              note: before.note,
            }
          : null,
        after: {
          year: entry.year,
          minimumMonthlyWage: entry.minimumMonthlyWage,
          transportAssistance: entry.transportAssistance,
          note: entry.note,
        },
        metadata: { year: entry.year, note: entry.note },
        createdAt: now,
      });
      args.completeInTransaction?.(tx, entry);
    },
    { behavior: 'immediate' }
  );

  return entry;
}
