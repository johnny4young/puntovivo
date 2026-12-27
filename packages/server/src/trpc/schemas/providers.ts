/**
 * Providers Zod Schemas
 *
 * Input/output validation schemas for provider tRPC procedures.
 *
 * @module trpc/schemas/providers
 */

import { z } from 'zod';
import { providerPersonTypeEnum } from '../../db/schema.js';
import { emailField, paginationInput } from './common.js';

export const providerPersonTypeSchema = z.enum(providerPersonTypeEnum);

export const listProvidersInput = paginationInput.extend({
  search: z.string().optional(),
  isActive: z.boolean().optional(),
});

export const getProviderInput = z.object({
  id: z.string().min(1, 'ID is required'),
});

export const createProviderInput = z.object({
  name: z.string().min(1, 'Name is required').max(255),
  taxId: z.string().optional(),
  isElectronicInvoicer: z.boolean().nullable().optional(),
  taxIdTypeCode: z.string().trim().max(10).nullable().optional(),
  taxIdCheckDigit: z.string().trim().max(2).nullable().optional(),
  isNonResident: z.boolean().optional(),
  postalCode: z.string().trim().max(20).nullable().optional(),
  countryCode: z.string().trim().max(4).nullable().optional(),
  personType: providerPersonTypeSchema.nullable().optional(),
  phone: z.string().optional(),
  // normalise (trim + lowercase) at the boundary.
  email: emailField('Invalid email address').optional(),
  address: z.string().optional(),
  cityId: z.string().optional(),
  contactName: z.string().optional(),
  isActive: z.boolean().default(true),
});

export const updateProviderInput = z.object({
  id: z.string().min(1, 'ID is required'),
  // optimistic-concurrency token (see updateCustomerInput).
  version: z.number().int().nonnegative(),
  name: z.string().min(1).max(255).optional(),
  taxId: z.string().nullable().optional(),
  isElectronicInvoicer: z.boolean().nullable().optional(),
  taxIdTypeCode: z.string().trim().max(10).nullable().optional(),
  taxIdCheckDigit: z.string().trim().max(2).nullable().optional(),
  isNonResident: z.boolean().optional(),
  postalCode: z.string().trim().max(20).nullable().optional(),
  countryCode: z.string().trim().max(4).nullable().optional(),
  personType: providerPersonTypeSchema.nullable().optional(),
  phone: z.string().nullable().optional(),
  email: emailField().nullable().optional(),
  address: z.string().nullable().optional(),
  cityId: z.string().nullable().optional(),
  contactName: z.string().nullable().optional(),
  isActive: z.boolean().optional(),
});

export const deleteProviderInput = z.object({
  id: z.string().min(1, 'ID is required'),
});

export const listProviderCategoryAssignmentsInput = z.object({
  providerId: z.string().min(1, 'Provider ID is required'),
});

export const replaceProviderCategoryAssignmentsInput = z.object({
  providerId: z.string().min(1, 'Provider ID is required'),
  categoryIds: z.array(z.string().min(1, 'Category ID is required')).max(1000),
});

export const searchProvidersInput = z.object({
  q: z.string().min(1, 'Search query is required'),
  limit: z.number().int().min(1).max(50).default(20),
});

export type ListProvidersInput = z.infer<typeof listProvidersInput>;
export type CreateProviderInput = z.infer<typeof createProviderInput>;
export type UpdateProviderInput = z.infer<typeof updateProviderInput>;
export type SearchProvidersInput = z.infer<typeof searchProvidersInput>;
export type ReplaceProviderCategoryAssignmentsInput = z.infer<
  typeof replaceProviderCategoryAssignmentsInput
>;
