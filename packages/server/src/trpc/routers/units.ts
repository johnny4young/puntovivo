/**
 * Units tRPC Router
 *
 * CRUD and search operations for measurement units with tenant isolation.
 *
 * Procedures:
 * - units.list
 * - units.getById
 * - units.create
 * - units.update
 * - units.delete
 * - units.search
 *
 * @module trpc/routers/units
 */

import { TRPCError } from '@trpc/server';
import { and, eq, like, or } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { router } from '../init.js';
import { tenantProcedure } from '../middleware/tenant.js';
import { adminProcedure } from '../middleware/roles.js';
import { units } from '../../db/schema.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import {
  lookupUnitStandard,
  matchesStandardCodeFactor,
} from '../../services/units/unit-standards.js';
import { resolveTenantLocale } from '../../services/tenant-locale.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { paginatedList } from '../lib/paginatedList.js';
import {
  createUnitInput,
  deleteUnitInput,
  getUnitInput,
  listUnitsInput,
  searchUnitsInput,
  updateUnitInput,
} from '../schemas/units.js';

function rethrowUnitAbbreviationConflict(error: unknown, abbreviation: string): never {
  if (
    error instanceof Error &&
    /UNIQUE constraint failed: units\.tenant_id, units\.abbreviation/i.test(error.message)
  ) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'UNIT_ABBREVIATION_CONFLICT',
      message: 'A unit with this abbreviation already exists',
      details: { abbreviation },
    });
  }
  throw error;
}

function unitAuditSnapshot(row: typeof units.$inferSelect) {
  return {
    name: row.name,
    abbreviation: row.abbreviation,
    dimension: row.dimension,
    standardCode: row.standardCode,
    referenceFactor: row.referenceFactor,
    isActive: row.isActive,
  };
}

export const unitsRouter = router({
  list: tenantProcedure.input(listUnitsInput).query(async ({ ctx, input }) => {
    const { page, perPage, search, isActive } = input;

    const conditions = [eq(units.tenantId, ctx.tenantId)];
    if (search) {
      conditions.push(
        or(like(units.name, `%${search}%`), like(units.abbreviation, `%${search}%`))!
      );
    }
    if (isActive !== undefined) {
      conditions.push(eq(units.isActive, isActive));
    }

    // A-22 — one predicate feeds both the page and the count.
    return paginatedList({ db: ctx.db, table: units, where: and(...conditions), page, perPage });
  }),

  getById: tenantProcedure.input(getUnitInput).query(async ({ ctx, input }) => {
    const unit = await ctx.db
      .select()
      .from(units)
      .where(and(eq(units.id, input.id), eq(units.tenantId, ctx.tenantId)))
      .get();

    if (!unit) {
      throw new TRPCError({ code: 'NOT_FOUND', message: 'Unit not found' });
    }

    return unit;
  }),

  create: adminProcedure.input(createUnitInput).mutation(async ({ ctx, input }) => {
    const now = new Date().toISOString();
    const id = nanoid();

    // Backfill dimension / standard code / reference factor from the
    // standards catalog when the operator did not supply them, respecting the
    // tenant's country convention and avoiding mismatched LBR codes.
    const tenantLocale = await resolveTenantLocale(ctx.db, ctx.tenantId);
    const standard = lookupUnitStandard(input.abbreviation, {
      countryCode: tenantLocale.countryCode,
      currency: tenantLocale.currency,
      isFallback: tenantLocale.isFallback,
    });
    const dimension = input.dimension ?? standard?.dimension ?? null;
    const canBackfillStandard =
      standard !== null &&
      (input.dimension === undefined || input.dimension === standard.dimension);
    const referenceFactor =
      input.referenceFactor ?? (canBackfillStandard ? standard.referenceFactor : null);
    const fallbackStandardCode =
      canBackfillStandard &&
      !(
        standard.standardCode !== null &&
        input.referenceFactor !== undefined &&
        !matchesStandardCodeFactor(standard.standardCode, input.referenceFactor)
      )
        ? standard.standardCode
        : null;
    const standardCode = input.standardCode ?? fallbackStandardCode;

    try {
      return ctx.db.transaction(
        tx => {
          tx.insert(units)
            .values({
              id,
              tenantId: ctx.tenantId,
              name: input.name,
              abbreviation: input.abbreviation,
              dimension,
              standardCode,
              referenceFactor,
              isActive: input.isActive,
              createdAt: now,
              updatedAt: now,
            })
            .run();

          enqueueSyncInTransaction(
            { ...ctx, db: tx },
            {
              entityType: 'units',
              entityId: id,
              operation: 'create',
              data: { id, ...input, dimension, standardCode, referenceFactor },
            }
          );

          const created = tx.select().from(units).where(eq(units.id, id)).get()!;
          writeAuditLog({
            tx,
            tenantId: ctx.tenantId,
            actorId: ctx.user!.id,
            action: 'unit.create',
            resourceType: 'unit',
            resourceId: id,
            before: null,
            after: unitAuditSnapshot(created),
          });

          return created;
        },
        { behavior: 'immediate' }
      );
    } catch (error) {
      rethrowUnitAbbreviationConflict(error, input.abbreviation);
    }
  }),

  update: adminProcedure.input(updateUnitInput).mutation(async ({ ctx, input }) => {
    const { id, ...updates } = input;

    const existing = await ctx.db
      .select()
      .from(units)
      .where(and(eq(units.id, id), eq(units.tenantId, ctx.tenantId)))
      .get();

    if (!existing) {
      throw new TRPCError({ code: 'NOT_FOUND', message: 'Unit not found' });
    }

    const now = new Date().toISOString();
    const updateData: Record<string, unknown> = { updatedAt: now };

    if (updates.name !== undefined) updateData.name = updates.name;
    if (updates.abbreviation !== undefined) updateData.abbreviation = updates.abbreviation;
    if (updates.dimension !== undefined) updateData.dimension = updates.dimension;
    if (updates.standardCode !== undefined) updateData.standardCode = updates.standardCode;
    if (updates.referenceFactor !== undefined) updateData.referenceFactor = updates.referenceFactor;
    if (updates.isActive !== undefined) updateData.isActive = updates.isActive;

    const effectiveReferenceFactor =
      updates.referenceFactor !== undefined ? updates.referenceFactor : existing.referenceFactor;
    const existingCodeUpper = existing.standardCode?.trim().toUpperCase() ?? null;
    const incomingCodeUnchanged =
      updates.standardCode === undefined ||
      updates.standardCode?.trim().toUpperCase() === existingCodeUpper;
    if (
      typeof effectiveReferenceFactor === 'number' &&
      Number.isFinite(effectiveReferenceFactor) &&
      effectiveReferenceFactor > 0 &&
      existingCodeUpper !== null &&
      !matchesStandardCodeFactor(existingCodeUpper, effectiveReferenceFactor) &&
      incomingCodeUnchanged
    ) {
      updateData.standardCode = null;
    }

    try {
      return ctx.db.transaction(
        tx => {
          const before = tx
            .select()
            .from(units)
            .where(and(eq(units.id, id), eq(units.tenantId, ctx.tenantId)))
            .get();
          const result = tx
            .update(units)
            .set(updateData)
            .where(and(eq(units.id, id), eq(units.tenantId, ctx.tenantId)))
            .run() as { changes?: number };
          // A concurrent delete since the existence check must not leave an intent.
          if (!result.changes) {
            throw new TRPCError({ code: 'NOT_FOUND', message: 'Unit not found' });
          }

          enqueueSyncInTransaction(
            { ...ctx, db: tx },
            {
              entityType: 'units',
              entityId: id,
              operation: 'update',
              data: { id, ...updateData },
            }
          );

          const updated = tx.select().from(units).where(eq(units.id, id)).get()!;
          writeAuditLog({
            tx,
            tenantId: ctx.tenantId,
            actorId: ctx.user!.id,
            action: 'unit.update',
            resourceType: 'unit',
            resourceId: id,
            before: before ? unitAuditSnapshot(before) : null,
            after: unitAuditSnapshot(updated),
          });

          return updated;
        },
        { behavior: 'immediate' }
      );
    } catch (error) {
      rethrowUnitAbbreviationConflict(error, updates.abbreviation ?? existing.abbreviation);
    }
  }),

  delete: adminProcedure.input(deleteUnitInput).mutation(async ({ ctx, input }) => {
    const existing = await ctx.db
      .select()
      .from(units)
      .where(and(eq(units.id, input.id), eq(units.tenantId, ctx.tenantId)))
      .get();

    if (!existing) {
      throw new TRPCError({ code: 'NOT_FOUND', message: 'Unit not found' });
    }

    return ctx.db.transaction(
      tx => {
        const result = tx
          .delete(units)
          .where(and(eq(units.id, input.id), eq(units.tenantId, ctx.tenantId)))
          .run() as { changes?: number };
        if (!result.changes) {
          throw new TRPCError({ code: 'NOT_FOUND', message: 'Unit not found' });
        }

        enqueueSyncInTransaction(
          { ...ctx, db: tx },
          {
            entityType: 'units',
            entityId: input.id,
            operation: 'delete',
            data: { id: input.id },
          }
        );
        writeAuditLog({
          tx,
          tenantId: ctx.tenantId,
          actorId: ctx.user!.id,
          action: 'unit.delete',
          resourceType: 'unit',
          resourceId: input.id,
          before: unitAuditSnapshot(existing),
          after: null,
        });

        return { success: true, id: input.id };
      },
      { behavior: 'immediate' }
    );
  }),

  search: tenantProcedure.input(searchUnitsInput).query(async ({ ctx, input }) => {
    const items = await ctx.db
      .select()
      .from(units)
      .where(
        and(
          eq(units.tenantId, ctx.tenantId),
          or(like(units.name, `%${input.q}%`), like(units.abbreviation, `%${input.q}%`))
        )
      )
      .limit(input.limit)
      .all();

    return { items };
  }),
});
