// customer domain shapes ( slice 28).

import type { SyncStatus } from '../ui';

export interface Customer {
  id: string;
  tenantId: string;
  name: string;
  email?: string | null;
  phone?: string | null;
  address?: string | null;
  city?: string | null;
  state?: string | null;
  postalCode?: string | null;
  country?: string | null;
  taxId?: string | null;
  identificationTypeId?: string | null;
  personTypeId?: string | null;
  regimeTypeId?: string | null;
  clientTypeId?: string | null;
  commercialActivityId?: string | null;
  notes?: string | null;
  // per-customer cupo de crédito. `0 = sin cupo` (no
  // limit); the server NOT-NULL default + Zod nonnegative refinement
  // make this always present.
  creditLimit?: number;
  // which catalog price (1 retail / 2 / 3) this customer buys at.
  priceTier?: 1 | 2 | 3;
  // Days from a credit sale's business date to its due date; null leaves charges without one.
  defaultCreditTermDays?: number | null;
  isActive: boolean;
  privacyStatus?: 'active' | 'anonymized';
  privacyDisposedAt?: string | null;
  createdAt: string;
  updatedAt: string;
  syncStatus?: SyncStatus | null;
  syncVersion?: number;
  // optimistic-concurrency token (round-tripped on update).
  version: number;
}

export interface CustomerCatalogItem {
  id: string;
  tenantId: string;
  code: string;
  name: string;
  description?: string | null;
  isActive: boolean;
  createdAt: string;
  updatedAt: string;
}
