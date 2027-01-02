/** Application service for tenant-scoped saved product import formats. */
import {
  findProductImportSignatureConflicts,
  normalizeProductImportFormatName,
  sanitizeProductImportMapping,
  type ProductImportSignatureConflict,
  type SavedProductImportFormat,
} from '@puntovivo/shared/product-import';
import { and, asc, eq, ne } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { nowIso, productImportFormats, type ProductImportFormatRow } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { assertVersionedWriteApplied } from '../../lib/optimisticVersion.js';
import type {
  CreateProductImportFormatInput,
  DeleteProductImportFormatInput,
  UpdateProductImportFormatInput,
} from '../../trpc/schemas/launchMigration.js';
import type { LaunchMigrationContext } from './types.js';

export const MAX_PRODUCT_IMPORT_FORMATS_PER_TENANT = 100;

function toSavedFormat(row: ProductImportFormatRow): SavedProductImportFormat {
  return {
    id: row.id,
    name: row.name,
    mapping: row.mapping,
    signature: row.signature,
    decimalFormat: row.decimalFormat,
    version: row.version,
    createdAt: row.createdAt,
    updatedAt: row.updatedAt,
  };
}

function isUniqueNameConstraintError(error: unknown): boolean {
  const err = error as {
    code?: string;
    message?: string;
    cause?: { code?: string; message?: string };
  };
  const code = err?.code ?? err?.cause?.code;
  const message = `${err?.message ?? ''} ${err?.cause?.message ?? ''}`;
  return (
    code === 'SQLITE_CONSTRAINT_UNIQUE' ||
    message.includes('idx_product_import_formats_tenant_name') ||
    message.includes('product_import_formats.tenant_id, product_import_formats.normalized_name')
  );
}

export async function listProductImportFormats(
  ctx: LaunchMigrationContext
): Promise<{ items: SavedProductImportFormat[] }> {
  const rows = await ctx.db
    .select()
    .from(productImportFormats)
    .where(eq(productImportFormats.tenantId, ctx.tenantId))
    .orderBy(asc(productImportFormats.normalizedName))
    .all();

  return { items: rows.map(toSavedFormat) };
}

export async function createProductImportFormat(
  ctx: LaunchMigrationContext,
  input: CreateProductImportFormatInput
): Promise<{
  format: SavedProductImportFormat;
  signatureConflicts: ProductImportSignatureConflict[];
}> {
  // Keep count, duplicate/conflict checks, and insert atomic in one synchronous transaction.
  return ctx.db.transaction(
    tx => {
      const existingRows = tx
        .select()
        .from(productImportFormats)
        .where(eq(productImportFormats.tenantId, ctx.tenantId))
        .orderBy(asc(productImportFormats.normalizedName))
        .all();

      if (existingRows.length >= MAX_PRODUCT_IMPORT_FORMATS_PER_TENANT) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'PRODUCT_IMPORT_FORMAT_LIMIT_REACHED',
          message: `Maximum of ${MAX_PRODUCT_IMPORT_FORMATS_PER_TENANT} saved import formats reached`,
          details: { limit: MAX_PRODUCT_IMPORT_FORMATS_PER_TENANT },
        });
      }

      const normalizedName = normalizeProductImportFormatName(input.name);
      if (existingRows.some(row => row.normalizedName === normalizedName)) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PRODUCT_IMPORT_FORMAT_NAME_DUPLICATE',
          message: `Import format "${input.name}" already exists`,
        });
      }

      const id = nanoid();
      const timestamp = nowIso();
      const mapping = sanitizeProductImportMapping(input.mapping);
      const signature = [...input.headers];

      try {
        tx.insert(productImportFormats)
          .values({
            id,
            tenantId: ctx.tenantId,
            name: input.name,
            normalizedName,
            mapping,
            signature,
            decimalFormat: input.decimalFormat,
            version: 0,
            createdBy: ctx.user.id,
            updatedBy: null,
            createdAt: timestamp,
            updatedAt: timestamp,
          })
          .run();
      } catch (error) {
        if (isUniqueNameConstraintError(error)) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'PRODUCT_IMPORT_FORMAT_NAME_DUPLICATE',
            message: `Import format "${input.name}" already exists`,
          });
        }
        throw error;
      }

      const inserted = tx
        .select()
        .from(productImportFormats)
        .where(
          and(eq(productImportFormats.id, id), eq(productImportFormats.tenantId, ctx.tenantId))
        )
        .get();

      if (!inserted) {
        throwServerError({
          trpcCode: 'NOT_FOUND',
          errorCode: 'PRODUCT_IMPORT_FORMAT_NOT_FOUND',
          message: 'Saved import format could not be loaded after creation',
        });
      }

      const format = toSavedFormat(inserted);
      const signatureConflicts = findProductImportSignatureConflicts(
        format.signature,
        existingRows.map(toSavedFormat)
      );

      return { format, signatureConflicts };
    },
    { behavior: 'immediate' }
  );
}

export async function updateProductImportFormat(
  ctx: LaunchMigrationContext,
  input: UpdateProductImportFormatInput
): Promise<{
  format: SavedProductImportFormat;
  signatureConflicts: ProductImportSignatureConflict[];
}> {
  const existing = await ctx.db
    .select()
    .from(productImportFormats)
    .where(
      and(eq(productImportFormats.id, input.id), eq(productImportFormats.tenantId, ctx.tenantId))
    )
    .get();

  if (!existing) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'PRODUCT_IMPORT_FORMAT_NOT_FOUND',
      message: 'Saved import format not found',
    });
  }

  const nextName = input.name ?? existing.name;
  const nextNormalizedName = normalizeProductImportFormatName(nextName);
  const nextMapping =
    input.mapping !== undefined ? sanitizeProductImportMapping(input.mapping) : existing.mapping;
  const nextSignature = input.headers !== undefined ? [...input.headers] : existing.signature;
  const nextDecimalFormat = input.decimalFormat ?? existing.decimalFormat;

  if (nextNormalizedName !== existing.normalizedName) {
    const duplicate = await ctx.db
      .select({ id: productImportFormats.id })
      .from(productImportFormats)
      .where(
        and(
          eq(productImportFormats.tenantId, ctx.tenantId),
          eq(productImportFormats.normalizedName, nextNormalizedName),
          ne(productImportFormats.id, input.id)
        )
      )
      .get();
    if (duplicate) {
      throwServerError({
        trpcCode: 'CONFLICT',
        errorCode: 'PRODUCT_IMPORT_FORMAT_NAME_DUPLICATE',
        message: `Import format "${nextName}" already exists`,
      });
    }
  }

  let updateResult: { changes: number };
  try {
    updateResult = await ctx.db
      .update(productImportFormats)
      .set({
        name: nextName,
        normalizedName: nextNormalizedName,
        mapping: nextMapping,
        signature: nextSignature,
        decimalFormat: nextDecimalFormat,
        version: input.version + 1,
        updatedBy: ctx.user.id,
        updatedAt: nowIso(),
      })
      .where(
        and(
          eq(productImportFormats.id, input.id),
          eq(productImportFormats.tenantId, ctx.tenantId),
          eq(productImportFormats.version, input.version)
        )
      )
      .run();
  } catch (error) {
    if (isUniqueNameConstraintError(error)) {
      throwServerError({
        trpcCode: 'CONFLICT',
        errorCode: 'PRODUCT_IMPORT_FORMAT_NAME_DUPLICATE',
        message: `Import format "${nextName}" already exists`,
      });
    }
    throw error;
  }

  assertVersionedWriteApplied('product_import_format', updateResult.changes, input.version);

  const updated = await ctx.db
    .select()
    .from(productImportFormats)
    .where(
      and(eq(productImportFormats.id, input.id), eq(productImportFormats.tenantId, ctx.tenantId))
    )
    .get();

  if (!updated) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'PRODUCT_IMPORT_FORMAT_NOT_FOUND',
      message: 'Saved import format not found after update',
    });
  }

  const allRows = await ctx.db
    .select()
    .from(productImportFormats)
    .where(eq(productImportFormats.tenantId, ctx.tenantId))
    .orderBy(asc(productImportFormats.normalizedName))
    .all();

  const format = toSavedFormat(updated);
  const signatureConflicts = findProductImportSignatureConflicts(
    format.signature,
    allRows.map(toSavedFormat),
    format.id
  );

  return { format, signatureConflicts };
}

export async function deleteProductImportFormat(
  ctx: LaunchMigrationContext,
  input: DeleteProductImportFormatInput
): Promise<{ deleted: true; id: string }> {
  const result = await ctx.db
    .delete(productImportFormats)
    .where(
      and(eq(productImportFormats.id, input.id), eq(productImportFormats.tenantId, ctx.tenantId))
    )
    .run();

  if (result.changes === 0) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'PRODUCT_IMPORT_FORMAT_NOT_FOUND',
      message: 'Saved import format not found',
    });
  }

  return { deleted: true, id: input.id };
}
