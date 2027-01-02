/**
 * Quotation Zod Schemas.
 *
 * The first slice ships CRUD + status transitions only — convert-to-sale,
 * version history, margin analysis, and follow-up reminders are deferred to
 * later steps.
 *
 * @module trpc/schemas/quotations
 */

import { z } from 'zod';
import { quotationStatusEnum } from '../../db/schema.js';

export const quotationStatusSchema = z.enum(quotationStatusEnum);

export const quotationItemInput = z.object({
  productId: z.string().min(1, 'Product ID is required'),
  quantity: z
    .number()
    .finite('Quantity must be a finite number')
    .positive('Quantity must be greater than zero'),
  /** Required: the priced unit at quote time (price-at-quote, not live price). */
  unitPrice: z
    .number()
    .finite('Unit price must be a finite number')
    .nonnegative('Unit price cannot be negative'),
  /** Per-line discount as a percentage (0–100). */
  discount: z
    .number()
    .finite('Discount must be a finite number')
    .min(0, 'Discount cannot be negative')
    .max(100, 'Discount cannot exceed 100%')
    .default(0),
  /** Per-line VAT rate as a percentage. Falls back to the product VAT when 0. */
  taxRate: z
    .number()
    .finite('Tax rate must be a finite number')
    .min(0, 'Tax rate cannot be negative')
    .default(0),
  taxComponents: z
    .array(z.object({ vatRateId: z.string().min(1) }).strict())
    .min(1)
    .max(4)
    .superRefine((components, ctx) => {
      const ids = components.map(component => component.vatRateId);
      if (new Set(ids).size !== ids.length) {
        ctx.addIssue({ code: 'custom', message: 'Tax components must be unique' });
      }
    })
    .optional(),
});

export const createQuotationInput = z.object({
  customerId: z.string().min(1).optional(),
  /** Explicit operator-selected catalog tier; customer selection never changes it silently. */
  priceTier: z.union([z.literal(1), z.literal(2), z.literal(3)]).default(1),
  // Same cap as sales.complete: a longer quotation could never be converted.
  items: z
    .array(quotationItemInput)
    .min(1, 'A quotation must include at least one product line')
    .max(200),
  /** ISO datetime — when the quotation expires. Optional. */
  validUntil: z.string().datetime({ offset: true }).optional(),
  notes: z.string().trim().max(1000).optional(),
  /**
   * Override the active site (defaults to the operator's `ctx.siteId`). Lets a
   * tenant-wide manager produce a quote scoped to a specific branch.
   */
  siteId: z.string().min(1).optional(),
});

export const listQuotationsInput = z
  .object({
    limit: z.number().int().positive().max(200).optional(),
    status: quotationStatusSchema.optional(),
    customerId: z.string().min(1).optional(),
    siteId: z.string().min(1).optional(),
  })
  .optional();

export const getQuotationInput = z.object({
  id: z.string().min(1, 'Quotation ID is required'),
});

export const updateQuotationStatusInput = z.object({
  id: z.string().min(1, 'Quotation ID is required'),
  /**
   * `converted` is not a manual transition. It is written only inside the
   * successful sale transaction together with the authoritative link.
   */
  status: z.enum(['sent', 'accepted', 'rejected', 'expired']),
});

export const deleteQuotationInput = z.object({
  id: z.string().min(1, 'Quotation ID is required'),
});

export type CreateQuotationInput = z.infer<typeof createQuotationInput>;
export type QuotationItemInput = z.infer<typeof quotationItemInput>;
export type ListQuotationsInput = z.infer<typeof listQuotationsInput>;
export type GetQuotationInput = z.infer<typeof getQuotationInput>;
export type UpdateQuotationStatusInput = z.infer<typeof updateQuotationStatusInput>;
export type DeleteQuotationInput = z.infer<typeof deleteQuotationInput>;
