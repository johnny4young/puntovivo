/**
 * Providers tRPC Router
 *
 * CRUD, search, and category-assignment operations for suppliers/providers with tenant isolation.
 *
 * @module trpc/routers/providers
 */

import { TRPCError } from '@trpc/server';
import { and, asc, eq, inArray, like, or, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createProvider } from '../../application/providers/index.js';
import { normalizeProviderTaxIdOnSave } from '../../application/providers/tax-id.js';
import type { DatabaseInstance } from '../../db/index.js';
import { assertVersionedWriteApplied } from '../../lib/optimisticVersion.js';
import {
  categories,
  categoryXProvider,
  cities,
  countries,
  departments,
  providerPayableCredits,
  providerPayableInvoices,
  providerPayablePayments,
  providers,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import { ensureCityExists } from '../../services/geography/city-validation.js';
import { adminProcedure } from '../middleware/roles.js';
import { tenantProcedure } from '../middleware/tenant.js';
import { router } from '../init.js';
import {
  createProviderInput,
  deleteProviderInput,
  getProviderInput,
  listProviderCategoryAssignmentsInput,
  listProvidersInput,
  replaceProviderCategoryAssignmentsInput,
  searchProvidersInput,
  updateProviderInput,
} from '../schemas/providers.js';

async function ensureTenantProvider(db: DatabaseInstance, tenantId: string, providerId: string) {
  const provider = await db
    .select()
    .from(providers)
    .where(and(eq(providers.id, providerId), eq(providers.tenantId, tenantId)))
    .get();

  if (!provider) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'Provider not found' });
  }

  return provider;
}

function buildProviderSelection() {
  return {
    id: providers.id,
    tenantId: providers.tenantId,
    name: providers.name,
    taxId: providers.taxId,
    isElectronicInvoicer: providers.isElectronicInvoicer,
    taxIdTypeCode: providers.taxIdTypeCode,
    taxIdCheckDigit: providers.taxIdCheckDigit,
    isNonResident: providers.isNonResident,
    postalCode: providers.postalCode,
    countryCode: providers.countryCode,
    personType: providers.personType,
    phone: providers.phone,
    email: providers.email,
    address: providers.address,
    cityId: providers.cityId,
    cityName: cities.name,
    cityCode: cities.code,
    departmentName: departments.name,
    departmentCode: departments.code,
    countryName: countries.name,
    contactName: providers.contactName,
    isActive: providers.isActive,
    // optimistic-concurrency token surfaced for the edit form.
    version: providers.version,
    createdAt: providers.createdAt,
    updatedAt: providers.updatedAt,
  };
}

export const providersRouter = router({
  list: tenantProcedure.input(listProvidersInput).query(async ({ ctx, input }) => {
    const { page, perPage, search, isActive } = input;
    const offset = (page - 1) * perPage;

    const conditions = [eq(providers.tenantId, ctx.tenantId)];
    if (search) {
      conditions.push(
        or(
          like(providers.name, `%${search}%`),
          like(providers.email, `%${search}%`),
          like(providers.phone, `%${search}%`),
          like(providers.contactName, `%${search}%`)
        )!
      );
    }
    if (isActive !== undefined) {
      conditions.push(eq(providers.isActive, isActive));
    }

    const where = and(...conditions);

    const [items, countResult] = await Promise.all([
      ctx.db
        .select(buildProviderSelection())
        .from(providers)
        .leftJoin(cities, eq(providers.cityId, cities.id))
        .leftJoin(departments, eq(cities.departmentId, departments.id))
        .leftJoin(countries, eq(departments.countryId, countries.id))
        .where(where)
        .limit(perPage)
        .offset(offset)
        .all(),
      ctx.db
        .select({ count: sql<number>`count(*)` })
        .from(providers)
        .leftJoin(cities, eq(providers.cityId, cities.id))
        .leftJoin(departments, eq(cities.departmentId, departments.id))
        .leftJoin(countries, eq(departments.countryId, countries.id))
        .where(where)
        .get(),
    ]);

    const providerIds = items.map(provider => provider.id);
    const assignmentCounts =
      providerIds.length > 0
        ? await ctx.db
            .select({
              providerId: categoryXProvider.providerId,
              count: sql<number>`count(*)`,
            })
            .from(categoryXProvider)
            .where(
              and(
                eq(categoryXProvider.tenantId, ctx.tenantId),
                inArray(categoryXProvider.providerId, providerIds)
              )
            )
            .groupBy(categoryXProvider.providerId)
            .all()
        : [];
    const assignmentCountByProviderId = new Map(
      assignmentCounts.map(item => [item.providerId, item.count])
    );
    const totalItems = countResult?.count ?? 0;

    return {
      items: items.map(provider => ({
        ...provider,
        assignedCategoryCount: assignmentCountByProviderId.get(provider.id) ?? 0,
      })),
      page,
      perPage,
      totalItems,
      totalPages: Math.ceil(totalItems / perPage),
    };
  }),

  getById: tenantProcedure.input(getProviderInput).query(async ({ ctx, input }) => {
    const provider = await ctx.db
      .select(buildProviderSelection())
      .from(providers)
      .leftJoin(cities, eq(providers.cityId, cities.id))
      .leftJoin(departments, eq(cities.departmentId, departments.id))
      .leftJoin(countries, eq(departments.countryId, countries.id))
      .where(and(eq(providers.id, input.id), eq(providers.tenantId, ctx.tenantId)))
      .get();

    if (!provider) {
      throw new TRPCError({ code: 'NOT_FOUND', message: 'Provider not found' });
    }

    return provider;
  }),

  create: adminProcedure.input(createProviderInput).mutation(async ({ ctx, input }) => {
    const createdProvider = await createProvider(ctx, input);
    const created = await ctx.db
      .select(buildProviderSelection())
      .from(providers)
      .leftJoin(cities, eq(providers.cityId, cities.id))
      .leftJoin(departments, eq(cities.departmentId, departments.id))
      .leftJoin(countries, eq(departments.countryId, countries.id))
      .where(and(eq(providers.id, createdProvider.id), eq(providers.tenantId, ctx.tenantId)))
      .get();

    return created!;
  }),

  update: adminProcedure.input(updateProviderInput).mutation(async ({ ctx, input }) => {
    const { id, ...updates } = input;
    const existing = await ensureTenantProvider(ctx.db, ctx.tenantId, id);

    const now = new Date().toISOString();
    // optimistic-concurrency bump (see the versioned WHERE below).
    const updateData: Record<string, unknown> = {
      updatedAt: now,
      version: input.version + 1,
    };
    const cityId =
      updates.cityId !== undefined
        ? await ensureCityExists(ctx.db, ctx.tenantId, updates.cityId)
        : undefined;

    const effectiveTaxIdTypeCode =
      updates.taxIdTypeCode !== undefined ? updates.taxIdTypeCode : existing.taxIdTypeCode;
    if (
      updates.taxId !== undefined ||
      updates.taxIdTypeCode !== undefined ||
      updates.taxIdCheckDigit !== undefined
    ) {
      const normalizedTax = normalizeProviderTaxIdOnSave({
        taxId: updates.taxId !== undefined ? updates.taxId : existing.taxId,
        taxIdTypeCode: effectiveTaxIdTypeCode,
        taxIdCheckDigit:
          updates.taxIdCheckDigit !== undefined
            ? updates.taxIdCheckDigit
            : updates.taxId !== undefined
              ? null
              : existing.taxIdCheckDigit,
      });
      if (normalizedTax.taxId !== undefined) updateData.taxId = normalizedTax.taxId;
      if (normalizedTax.taxIdCheckDigit !== undefined) {
        updateData.taxIdCheckDigit = normalizedTax.taxIdCheckDigit;
      }
    }

    if (updates.name !== undefined) updateData.name = updates.name;
    if (updates.isElectronicInvoicer !== undefined) {
      updateData.isElectronicInvoicer = updates.isElectronicInvoicer;
    }
    if (updates.taxIdTypeCode !== undefined) updateData.taxIdTypeCode = updates.taxIdTypeCode;
    if (updates.isNonResident !== undefined) updateData.isNonResident = updates.isNonResident;
    if (updates.postalCode !== undefined) updateData.postalCode = updates.postalCode;
    if (updates.countryCode !== undefined) {
      updateData.countryCode = updates.countryCode ? updates.countryCode.toUpperCase() : null;
    }
    if (updates.personType !== undefined) updateData.personType = updates.personType;
    if (updates.phone !== undefined) updateData.phone = updates.phone;
    if (updates.email !== undefined) updateData.email = updates.email;
    if (updates.address !== undefined) updateData.address = updates.address;
    if (updates.cityId !== undefined) updateData.cityId = cityId;
    if (updates.contactName !== undefined) updateData.contactName = updates.contactName;
    if (updates.isActive !== undefined) updateData.isActive = updates.isActive;

    // optimistic-concurrency guard. `ensureTenantProvider` above
    // already established existence + tenant scope, so a zero-change result
    // here means another tab bumped the version first.
    return ctx.db.transaction(
      tx => {
        const versionedUpdate = tx
          .update(providers)
          .set(updateData)
          .where(
            and(
              eq(providers.id, id),
              eq(providers.tenantId, ctx.tenantId),
              eq(providers.version, input.version)
            )
          )
          .run() as { changes?: number };
        assertVersionedWriteApplied('provider', versionedUpdate.changes ?? 0, input.version);

        enqueueSyncInTransaction(
          { ...ctx, db: tx },
          {
            entityType: 'providers',
            entityId: id,
            operation: 'update',
            data: { id, ...updateData },
          }
        );

        const updated = tx
          .select(buildProviderSelection())
          .from(providers)
          .leftJoin(cities, eq(providers.cityId, cities.id))
          .leftJoin(departments, eq(cities.departmentId, departments.id))
          .leftJoin(countries, eq(departments.countryId, countries.id))
          .where(and(eq(providers.id, id), eq(providers.tenantId, ctx.tenantId)))
          .get();

        return updated!;
      },
      { behavior: 'immediate' }
    );
  }),

  listCategoryAssignments: adminProcedure
    .input(listProviderCategoryAssignmentsInput)
    .query(async ({ ctx, input }) => {
      await ensureTenantProvider(ctx.db, ctx.tenantId, input.providerId);

      const items = await ctx.db
        .select({
          id: categoryXProvider.id,
          categoryId: categoryXProvider.categoryId,
          name: categories.name,
          description: categories.description,
          parentId: categories.parentId,
          createdAt: categoryXProvider.createdAt,
          updatedAt: categoryXProvider.updatedAt,
        })
        .from(categoryXProvider)
        .innerJoin(categories, eq(categoryXProvider.categoryId, categories.id))
        .where(
          and(
            eq(categoryXProvider.tenantId, ctx.tenantId),
            eq(categoryXProvider.providerId, input.providerId)
          )
        )
        .orderBy(asc(categories.name))
        .all();

      return {
        items,
        providerId: input.providerId,
        categoryIds: items.map(item => item.categoryId),
      };
    }),

  replaceCategoryAssignments: adminProcedure
    .input(replaceProviderCategoryAssignmentsInput)
    .mutation(async ({ ctx, input }) => {
      await ensureTenantProvider(ctx.db, ctx.tenantId, input.providerId);

      const uniqueCategoryIds = [...new Set(input.categoryIds)];
      const now = new Date().toISOString();

      // Read the current assignments inside the write lock so the diff and its
      // intents describe exactly what this transaction changes.
      ctx.db.transaction(
        tx => {
          const availableCategories =
            uniqueCategoryIds.length > 0
              ? tx
                  .select({ id: categories.id })
                  .from(categories)
                  .where(
                    and(
                      eq(categories.tenantId, ctx.tenantId),
                      inArray(categories.id, uniqueCategoryIds)
                    )
                  )
                  .all()
              : [];

          if (availableCategories.length !== uniqueCategoryIds.length) {
            throw new TRPCError({
              code: 'BAD_REQUEST',
              message: 'One or more selected categories were not found',
            });
          }

          const existingAssignments = tx
            .select({
              id: categoryXProvider.id,
              categoryId: categoryXProvider.categoryId,
            })
            .from(categoryXProvider)
            .where(
              and(
                eq(categoryXProvider.tenantId, ctx.tenantId),
                eq(categoryXProvider.providerId, input.providerId)
              )
            )
            .all();

          const existingCategoryIds = new Set(
            existingAssignments.map(assignment => assignment.categoryId)
          );
          const nextCategoryIds = new Set(uniqueCategoryIds);
          const removedAssignments = existingAssignments.filter(
            assignment => !nextCategoryIds.has(assignment.categoryId)
          );
          const addedAssignments = uniqueCategoryIds
            .filter(categoryId => !existingCategoryIds.has(categoryId))
            .map(categoryId => ({ assignmentId: nanoid(), categoryId }));
          const syncCtx = { ...ctx, db: tx };

          for (const assignment of removedAssignments) {
            tx.delete(categoryXProvider).where(eq(categoryXProvider.id, assignment.id)).run();
            enqueueSyncInTransaction(syncCtx, {
              entityType: 'category_x_provider',
              entityId: assignment.id,
              operation: 'delete',
              data: {
                id: assignment.id,
                providerId: input.providerId,
                categoryId: assignment.categoryId,
              },
            });
          }

          for (const { assignmentId, categoryId } of addedAssignments) {
            tx.insert(categoryXProvider)
              .values({
                id: assignmentId,
                tenantId: ctx.tenantId,
                providerId: input.providerId,
                categoryId,
                createdAt: now,
                updatedAt: now,
              })
              .run();
            enqueueSyncInTransaction(syncCtx, {
              entityType: 'category_x_provider',
              entityId: assignmentId,
              operation: 'create',
              data: { id: assignmentId, providerId: input.providerId, categoryId },
            });
          }
        },
        { behavior: 'immediate' }
      );

      return {
        success: true,
        providerId: input.providerId,
        categoryIds: uniqueCategoryIds,
      };
    }),

  delete: adminProcedure.input(deleteProviderInput).mutation(async ({ ctx, input }) => {
    await ensureTenantProvider(ctx.db, ctx.tenantId, input.id);

    // Every existence check and the delete itself run in ONE immediate write
    // transaction. Read first and delete afterwards and a payable command can
    // commit in between: the counts return zero, the delete then trips the
    // restrictive foreign key, and SQLite raises the raw constraint failure
    // that this precheck exists to replace.
    ctx.db.transaction(
      tx => {
        const categoryAssignmentCount = tx
          .select({ count: sql<number>`count(*)` })
          .from(categoryXProvider)
          .where(
            and(
              eq(categoryXProvider.tenantId, ctx.tenantId),
              eq(categoryXProvider.providerId, input.id)
            )
          )
          .get();

        if ((categoryAssignmentCount?.count ?? 0) > 0) {
          throw new TRPCError({
            code: 'BAD_REQUEST',
            message: 'Provider has assigned categories. Remove them before deleting the provider.',
          });
        }

        // The payable tables reference providers with a restrictive foreign key,
        // so a provider carrying financial history cannot be deleted. Without
        // this precheck SQLite raises a raw constraint failure that surfaces as a
        // generic internal error, which tells the operator nothing about what to
        // do. Financial history is also not something a delete should silently
        // cascade away: the answer is to deactivate the provider instead.
        const payableHistoryCount = tx
          .select({ count: sql<number>`count(*)` })
          .from(providerPayableInvoices)
          .where(
            and(
              eq(providerPayableInvoices.tenantId, ctx.tenantId),
              eq(providerPayableInvoices.providerId, input.id)
            )
          )
          .get();

        const payableSourceCount = tx
          .select({ count: sql<number>`count(*)` })
          .from(providerPayablePayments)
          .where(
            and(
              eq(providerPayablePayments.tenantId, ctx.tenantId),
              eq(providerPayablePayments.providerId, input.id)
            )
          )
          .get();

        const payableCreditCount = tx
          .select({ count: sql<number>`count(*)` })
          .from(providerPayableCredits)
          .where(
            and(
              eq(providerPayableCredits.tenantId, ctx.tenantId),
              eq(providerPayableCredits.providerId, input.id)
            )
          )
          .get();

        const historyRows =
          (payableHistoryCount?.count ?? 0) +
          (payableSourceCount?.count ?? 0) +
          (payableCreditCount?.count ?? 0);
        if (historyRows > 0) {
          throwServerError({
            trpcCode: 'BAD_REQUEST',
            errorCode: 'PROVIDER_HAS_PAYABLE_HISTORY',
            message: 'Provider has supplier payable history and cannot be deleted',
            details: { providerId: input.id },
          });
        }

        const result = tx
          .delete(providers)
          .where(and(eq(providers.id, input.id), eq(providers.tenantId, ctx.tenantId)))
          .run() as { changes?: number };
        if (!result.changes) {
          throw new TRPCError({ code: 'NOT_FOUND', message: 'Provider not found' });
        }

        enqueueSyncInTransaction(
          { ...ctx, db: tx },
          {
            entityType: 'providers',
            entityId: input.id,
            operation: 'delete',
            data: { id: input.id },
          }
        );
      },
      { behavior: 'immediate' }
    );

    return { success: true, id: input.id };
  }),

  search: tenantProcedure.input(searchProvidersInput).query(async ({ ctx, input }) => {
    const items = await ctx.db
      .select(buildProviderSelection())
      .from(providers)
      .leftJoin(cities, eq(providers.cityId, cities.id))
      .leftJoin(departments, eq(cities.departmentId, departments.id))
      .leftJoin(countries, eq(departments.countryId, countries.id))
      .where(
        and(
          eq(providers.tenantId, ctx.tenantId),
          or(
            like(providers.name, `%${input.q}%`),
            like(providers.email, `%${input.q}%`),
            like(providers.phone, `%${input.q}%`),
            like(providers.taxId, `%${input.q}%`),
            like(providers.contactName, `%${input.q}%`),
            like(cities.name, `%${input.q}%`),
            like(departments.name, `%${input.q}%`),
            like(countries.name, `%${input.q}%`)
          )!
        )
      )
      .limit(input.limit)
      .all();

    return { items };
  }),
});
