/** Launch-migration product import contracts. */
import {
  foldImportHeaderKey,
  MAX_IMPORT_COLUMNS,
  MAX_IMPORT_HEADER_LENGTH,
  normalizeImportHeader,
  PRODUCT_IMPORT_FIELDS,
} from '@puntovivo/shared/product-import';
import { z } from 'zod';

export const importDecimalFormatSchema = z.enum(['auto', 'dot', 'comma']);
export const launchImportDataModeSchema = z.enum(['demo', 'real']);

// Keep the transport bounded while allowing application validation to return
// row-level field issues instead of rejecting an otherwise previewable file.
const importCell = z.string().max(4_000).optional();

function addUniqueRowNumberIssues(
  rows: ReadonlyArray<{ rowNumber: number }>,
  ctx: z.RefinementCtx
) {
  const seen = new Set<number>();
  rows.forEach((row, index) => {
    if (seen.has(row.rowNumber)) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        path: [index, 'rowNumber'],
        message: 'Import row numbers must be unique',
      });
    }
    seen.add(row.rowNumber);
  });
}

export const launchProductImportRowSchema = z
  .object({
    rowNumber: z.number().int().min(2).max(1_000_000),
    values: z
      .object({
        name: importCell,
        sku: importCell,
        description: importCell,
        barcode: importCell,
        unit: importCell,
        price: importCell,
        price2: importCell,
        price3: importCell,
        cost: importCell,
        stock: importCell,
        minStock: importCell,
        taxName: importCell,
        taxRate: importCell,
        tracksStock: importCell,
        tracksLots: importCell,
      })
      .strict(),
  })
  .strict();

export const MAX_PRODUCT_IMPORT_ROWS = 2_000;

const launchProductImportRowsSchema = z
  .array(launchProductImportRowSchema)
  .min(1, 'At least one import row is required')
  .max(
    MAX_PRODUCT_IMPORT_ROWS,
    `A single product import can contain at most ${MAX_PRODUCT_IMPORT_ROWS} rows`
  )
  .superRefine(addUniqueRowNumberIssues);

export const previewLaunchProductImportInput = z
  .object({
    dataMode: launchImportDataModeSchema,
    sourceName: z.string().trim().min(1).max(240),
    decimalFormat: importDecimalFormatSchema.default('auto'),
    rows: launchProductImportRowsSchema,
  })
  .strict();

export const commitLaunchProductImportInput = previewLaunchProductImportInput.extend({
  confirmedRealData: z.literal(true),
  dataMode: z.literal('real'),
  previewHash: z.string().regex(/^[a-f0-9]{64}$/),
});

export const launchCustomerImportRowSchema = z
  .object({
    rowNumber: z.number().int().min(2).max(1_000_000),
    values: z
      .object({
        name: importCell,
        taxId: importCell,
        email: importCell,
        phone: importCell,
        address: importCell,
        city: importCell,
        state: importCell,
        postalCode: importCell,
        country: importCell,
        notes: importCell,
      })
      .strict(),
  })
  .strict();

const launchCustomerImportRowsSchema = z
  .array(launchCustomerImportRowSchema)
  .min(1, 'At least one import row is required')
  .max(500, 'A single import can contain at most 500 rows')
  .superRefine(addUniqueRowNumberIssues);

export const previewLaunchCustomerImportInput = z
  .object({
    dataMode: launchImportDataModeSchema,
    sourceName: z.string().trim().min(1).max(240),
    rows: launchCustomerImportRowsSchema,
  })
  .strict();

export const commitLaunchCustomerImportInput = previewLaunchCustomerImportInput.extend({
  confirmedRealData: z.literal(true),
  dataMode: z.literal('real'),
  previewHash: z.string().regex(/^[a-f0-9]{64}$/),
});

export const launchProviderImportRowSchema = z
  .object({
    rowNumber: z.number().int().min(2).max(1_000_000),
    values: z
      .object({
        name: importCell,
        taxId: importCell,
        email: importCell,
        phone: importCell,
        address: importCell,
        contactName: importCell,
        cityCode: importCell,
      })
      .strict(),
  })
  .strict();

const launchProviderImportRowsSchema = z
  .array(launchProviderImportRowSchema)
  .min(1, 'At least one import row is required')
  .max(500, 'A single import can contain at most 500 rows')
  .superRefine(addUniqueRowNumberIssues);

export const previewLaunchProviderImportInput = z
  .object({
    dataMode: launchImportDataModeSchema,
    sourceName: z.string().trim().min(1).max(240),
    rows: launchProviderImportRowsSchema,
  })
  .strict();

export const commitLaunchProviderImportInput = previewLaunchProviderImportInput.extend({
  confirmedRealData: z.literal(true),
  dataMode: z.literal('real'),
  previewHash: z.string().regex(/^[a-f0-9]{64}$/),
});

export const launchCustomerBalanceImportRowSchema = z
  .object({
    rowNumber: z.number().int().min(2).max(1_000_000),
    values: z
      .object({
        taxId: importCell,
        email: importCell,
        openingBalance: importCell,
        note: importCell,
      })
      .strict(),
  })
  .strict();

const launchCustomerBalanceImportRowsSchema = z
  .array(launchCustomerBalanceImportRowSchema)
  .min(1, 'At least one import row is required')
  .max(500, 'A single import can contain at most 500 rows')
  .superRefine(addUniqueRowNumberIssues);

export const previewLaunchCustomerBalanceImportInput = z
  .object({
    dataMode: launchImportDataModeSchema,
    sourceName: z.string().trim().min(1).max(240),
    decimalFormat: importDecimalFormatSchema.default('auto'),
    rows: launchCustomerBalanceImportRowsSchema,
  })
  .strict();

export const commitLaunchCustomerBalanceImportInput =
  previewLaunchCustomerBalanceImportInput.extend({
    confirmedRealData: z.literal(true),
    dataMode: z.literal('real'),
    previewHash: z.string().regex(/^[a-f0-9]{64}$/),
  });

export const launchOpeningCashImportRowSchema = z
  .object({
    rowNumber: z.number().int().min(2).max(1_000_000),
    values: z
      .object({
        siteName: importCell,
        registerName: importCell,
        openingFloat: importCell,
        denominations: importCell,
      })
      .strict(),
  })
  .strict();

const launchOpeningCashImportRowsSchema = z
  .array(launchOpeningCashImportRowSchema)
  .min(1, 'At least one import row is required')
  .max(500, 'A single import can contain at most 500 rows')
  .superRefine(addUniqueRowNumberIssues);

export const previewLaunchOpeningCashImportInput = z
  .object({
    dataMode: launchImportDataModeSchema,
    sourceName: z.string().trim().min(1).max(240),
    decimalFormat: importDecimalFormatSchema.default('auto'),
    rows: launchOpeningCashImportRowsSchema,
  })
  .strict();

export const commitLaunchOpeningCashImportInput = previewLaunchOpeningCashImportInput.extend({
  confirmedRealData: z.literal(true),
  dataMode: z.literal('real'),
  previewHash: z.string().regex(/^[a-f0-9]{64}$/),
});

export const launchFiscalProfileImportRowSchema = z
  .object({
    rowNumber: z.number().int().min(2).max(1_000_000),
    values: z
      .object({
        countryCode: importCell,
        taxIdentifier: importCell,
        economicActivityCode: importCell,
        issueLocation: importCell,
        administrativeAreaCode: importCell,
        environment: importCell,
        siteName: importCell,
        resolutionNumber: importCell,
        resolutionDate: importCell,
        numberingPrefix: importCell,
        rangeFrom: importCell,
        rangeTo: importCell,
        validFrom: importCell,
        validUntil: importCell,
      })
      .strict(),
  })
  .strict();

const launchFiscalProfileImportRowsSchema = z
  .array(launchFiscalProfileImportRowSchema)
  .min(1, 'At least one import row is required')
  .max(50, 'A fiscal-profile import can contain at most 50 rows')
  .superRefine(addUniqueRowNumberIssues);

export const previewLaunchFiscalProfileImportInput = z
  .object({
    dataMode: launchImportDataModeSchema,
    sourceName: z.string().trim().min(1).max(240),
    rows: launchFiscalProfileImportRowsSchema,
  })
  .strict();

export const commitLaunchFiscalProfileImportInput = previewLaunchFiscalProfileImportInput.extend({
  confirmedRealData: z.literal(true),
  dataMode: z.literal('real'),
  previewHash: z.string().regex(/^[a-f0-9]{64}$/),
});

const importHeaderSchema = z.string().trim().min(1).max(MAX_IMPORT_HEADER_LENGTH);

export const productImportHeadersSchema = z
  .array(importHeaderSchema)
  .min(1, 'At least one header column is required')
  .max(MAX_IMPORT_COLUMNS, `At most ${MAX_IMPORT_COLUMNS} header columns are allowed`)
  .superRefine((headers, ctx) => {
    const seen = new Set<string>();
    headers.forEach((header, index) => {
      const folded = foldImportHeaderKey(header);
      if (seen.has(folded)) {
        ctx.addIssue({
          code: z.ZodIssueCode.custom,
          path: [index],
          message: 'Header columns must be unique',
        });
      }
      seen.add(folded);
    });
  });

const optionalMappedHeader = importHeaderSchema.optional();

export const productImportFormatMappingSchema = z
  .object({
    name: importHeaderSchema,
    sku: importHeaderSchema,
    description: optionalMappedHeader,
    barcode: optionalMappedHeader,
    unit: optionalMappedHeader,
    price: optionalMappedHeader,
    price2: optionalMappedHeader,
    price3: optionalMappedHeader,
    cost: optionalMappedHeader,
    stock: optionalMappedHeader,
    minStock: optionalMappedHeader,
    taxName: optionalMappedHeader,
    taxRate: optionalMappedHeader,
    tracksStock: optionalMappedHeader,
    tracksLots: optionalMappedHeader,
  })
  .strict()
  .superRefine((mapping, ctx) => {
    for (const field of PRODUCT_IMPORT_FIELDS) {
      const value = mapping[field];
      if (value !== undefined && normalizeImportHeader(value).length === 0) {
        ctx.addIssue({
          code: z.ZodIssueCode.custom,
          path: [field],
          message: 'Mapped headers must include at least one letter or digit',
        });
      }
    }
  });

function validateMappedHeadersPresent(
  headers: readonly string[],
  mapping: Partial<Record<(typeof PRODUCT_IMPORT_FIELDS)[number], string | undefined>>,
  ctx: z.RefinementCtx
) {
  const headerSet = new Set(headers);
  for (const field of PRODUCT_IMPORT_FIELDS) {
    const value = mapping[field];
    if (value !== undefined && !headerSet.has(value)) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        path: ['mapping', field],
        message: 'Mapped header must exist in file headers',
      });
    }
  }
}

export const createProductImportFormatInput = z
  .object({
    name: z.string().trim().min(1).max(120),
    headers: productImportHeadersSchema,
    mapping: productImportFormatMappingSchema,
    decimalFormat: importDecimalFormatSchema.default('auto'),
  })
  .strict()
  .superRefine((input, ctx) => {
    validateMappedHeadersPresent(input.headers, input.mapping, ctx);
  });

export const updateProductImportFormatInput = z
  .object({
    id: z.string().trim().min(1).max(64),
    version: z.number().int().min(0),
    name: z.string().trim().min(1).max(120).optional(),
    headers: productImportHeadersSchema.optional(),
    mapping: productImportFormatMappingSchema.optional(),
    decimalFormat: importDecimalFormatSchema.optional(),
  })
  .strict()
  .superRefine((input, ctx) => {
    if (
      input.name === undefined &&
      input.mapping === undefined &&
      input.decimalFormat === undefined
    ) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        path: [],
        message: 'At least one field must be provided to update',
      });
    }
    if (input.mapping !== undefined && input.headers === undefined) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        path: ['headers'],
        message: 'Headers are required when updating mapping',
      });
    }
    if (input.headers !== undefined && input.mapping === undefined) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        path: ['mapping'],
        message: 'Mapping is required when updating headers',
      });
    }
    if (input.headers !== undefined && input.mapping !== undefined) {
      validateMappedHeadersPresent(input.headers, input.mapping, ctx);
    }
  });

export const deleteProductImportFormatInput = z
  .object({
    id: z.string().trim().min(1).max(64),
  })
  .strict();

export type ImportDecimalFormat = z.infer<typeof importDecimalFormatSchema>;
export type LaunchImportDataMode = z.infer<typeof launchImportDataModeSchema>;
export type LaunchProductImportRow = z.infer<typeof launchProductImportRowSchema>;
export type PreviewLaunchProductImportInput = z.infer<typeof previewLaunchProductImportInput>;
export type CommitLaunchProductImportInput = z.infer<typeof commitLaunchProductImportInput>;
export type LaunchCustomerImportRow = z.infer<typeof launchCustomerImportRowSchema>;
export type PreviewLaunchCustomerImportInput = z.infer<typeof previewLaunchCustomerImportInput>;
export type CommitLaunchCustomerImportInput = z.infer<typeof commitLaunchCustomerImportInput>;
export type LaunchProviderImportRow = z.infer<typeof launchProviderImportRowSchema>;
export type PreviewLaunchProviderImportInput = z.infer<typeof previewLaunchProviderImportInput>;
export type CommitLaunchProviderImportInput = z.infer<typeof commitLaunchProviderImportInput>;
export type LaunchCustomerBalanceImportRow = z.infer<typeof launchCustomerBalanceImportRowSchema>;
export type PreviewLaunchCustomerBalanceImportInput = z.infer<
  typeof previewLaunchCustomerBalanceImportInput
>;
export type CommitLaunchCustomerBalanceImportInput = z.infer<
  typeof commitLaunchCustomerBalanceImportInput
>;
export type LaunchOpeningCashImportRow = z.infer<typeof launchOpeningCashImportRowSchema>;
export type PreviewLaunchOpeningCashImportInput = z.infer<
  typeof previewLaunchOpeningCashImportInput
>;
export type CommitLaunchOpeningCashImportInput = z.infer<typeof commitLaunchOpeningCashImportInput>;
export type LaunchFiscalProfileImportRow = z.infer<typeof launchFiscalProfileImportRowSchema>;
export type PreviewLaunchFiscalProfileImportInput = z.infer<
  typeof previewLaunchFiscalProfileImportInput
>;
export type CommitLaunchFiscalProfileImportInput = z.infer<
  typeof commitLaunchFiscalProfileImportInput
>;
export type CreateProductImportFormatInput = z.infer<typeof createProductImportFormatInput>;
export type UpdateProductImportFormatInput = z.infer<typeof updateProductImportFormatInput>;
export type DeleteProductImportFormatInput = z.infer<typeof deleteProductImportFormatInput>;
