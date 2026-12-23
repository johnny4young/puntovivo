/**
 * Zod schemas for the inventory-lots router (Auditoría 2026-07).
 *
 * @module trpc/schemas/inventoryLots
 */

import { z } from 'zod';
import { isoDateField } from './common.js';

/** ISO date (YYYY-MM-DD) or full ISO timestamp. */
const isoDate = isoDateField();

export const receiveLotInput = z.object({
  siteId: z.string().min(1, 'Site is required'),
  productId: z.string().min(1, 'Product is required'),
  lotNumber: z.string().trim().min(1, 'Lot number is required').max(120),
  expiresAt: isoDate.nullable().optional(),
  quantity: z.number().positive('Quantity must be greater than zero'),
  unitCost: z.number().min(0, 'Unit cost cannot be negative'),
  notes: z.string().trim().max(500).nullable().optional(),
});

export const listLotsInput = z.object({
  siteId: z.string().min(1, 'Site is required'),
  productId: z.string().min(1, 'Product is required'),
  activeOnly: z.boolean().default(false),
});

export const expiringLotsInput = z.object({
  /** Look-ahead window in days from now (default 30). */
  withinDays: z.number().int().min(0).max(3650).default(30),
  siteId: z.string().min(1).optional(),
});

/** radar CTA: the lot to suggest a discount for. The percent is
 * computed server-side from the expiry tiers; the client never sends it. */
export const suggestDiscountInput = z.object({
  lotId: z.string().min(1, 'Lot id is required'),
});

/** retire an active suggestion from the radar. */
export const dismissSuggestionInput = z.object({
  suggestionId: z.string().min(1, 'Suggestion id is required'),
});

/** POS badge / radar read of active suggestions. */
export const activeSuggestionsInput = z
  .object({
    siteId: z.string().min(1).optional(),
  })
  .optional();

export const adjustUntouchedUnitCostInput = z
  .object({
    lotId: z.string().min(1, 'Lot id is required'),
    newUnitCost: z.number().finite().min(0, 'Unit cost cannot be negative').optional(),
    /** Exact corrected value of the whole lot, for costs a rounded unit cost cannot express. */
    newTotalValue: z.number().finite().min(0, 'Lot value cannot be negative').optional(),
    expectedVersion: z.number().int().min(0),
    reason: z.string().trim().min(5, 'A reason is required').max(300),
  })
  .refine(input => (input.newUnitCost === undefined) !== (input.newTotalValue === undefined), {
    message: 'Provide either the unit cost or the lot value',
    path: ['newUnitCost'],
  });

export type ReceiveLotInputSchema = z.infer<typeof receiveLotInput>;
export type ListLotsInputSchema = z.infer<typeof listLotsInput>;
export type ExpiringLotsInputSchema = z.infer<typeof expiringLotsInput>;
export type SuggestDiscountInputSchema = z.infer<typeof suggestDiscountInput>;
export type DismissSuggestionInputSchema = z.infer<typeof dismissSuggestionInput>;
export type ActiveSuggestionsInputSchema = z.infer<typeof activeSuggestionsInput>;
export type AdjustUntouchedUnitCostInput = z.infer<typeof adjustUntouchedUnitCostInput>;
