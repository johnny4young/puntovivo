/**
 * Purchase shared helpers (validation, site/sequential/balance context, notes).
 *
 * extracted verbatim from the former monolithic
 * `trpc/routers/purchases.ts` during the megafile decomposition. The `db`
 * parameters are typed `DatabaseInstance` (the standalone DB type) rather
 * than `Context['db']` so the application layer stays decoupled from the
 * tRPC context — the underlying type is identical.
 *
 * @module application/purchases/helpers
 */
import { TRPCError } from '@trpc/server';
import { normalizedQuantity as resolveNormalizedQuantity } from '@puntovivo/shared/unit-math';
import { and, asc, eq, inArray } from 'drizzle-orm';

import type { DatabaseInstance } from '../../db/index.js';
import { inventoryBalances, providers, sequentials, sites } from '../../db/schema.js';
import { ensureInventoryBalancesForSite } from '../../services/inventory-balances.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { resolveWriteSiteIdOrRejectMultiSite } from '../../trpc/middleware/tenantSite.js';
import type { PurchaseSequentialContext, PurchaseSiteContext } from './types.js';

export function buildVoidedPurchaseNotes(existingNotes: string | null, reason: string | undefined) {
  if (!reason) {
    return `${existingNotes ? `${existingNotes} | ` : ''}Voided`;
  }

  return `${existingNotes ? `${existingNotes} | ` : ''}Voided: ${reason}`;
}

export function buildReturnedPurchaseNotes(
  existingNotes: string | null,
  reason: string | undefined
) {
  if (!reason) {
    return existingNotes;
  }

  return `${existingNotes ? `${existingNotes} | ` : ''}Returned: ${reason}`;
}

export function getNormalizedPurchaseQuantity(quantity: number, equivalence: number) {
  try {
    return resolveNormalizedQuantity(quantity, equivalence);
  } catch (error) {
    if (!(error instanceof RangeError)) throw error;
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'The selected quantity must resolve to a positive stock quantity',
    });
  }
}

export function getPurchaseSiteContextInTransaction(
  db: DatabaseInstance,
  tenantId: string,
  preferredSiteId: string | null,
  fallbackSiteId: string
): PurchaseSiteContext {
  const resolvedSiteId = preferredSiteId ?? fallbackSiteId;
  const site = db
    .select({
      id: sites.id,
      name: sites.name,
      isActive: sites.isActive,
    })
    .from(sites)
    .where(and(eq(sites.tenantId, tenantId), eq(sites.id, resolvedSiteId)))
    .get();

  if (!site || site.isActive === false) {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Selected purchase site was not found or is inactive',
    });
  }

  return {
    id: site.id,
    name: site.name,
  };
}

export function getInventoryBalanceStateForSite(
  db: DatabaseInstance,
  tenantId: string,
  siteId: string,
  productIds: string[]
) {
  if (productIds.length === 0) {
    return new Map<string, number>();
  }

  ensureInventoryBalancesForSite(db, tenantId, siteId);

  const balances = db
    .select({
      productId: inventoryBalances.productId,
      onHand: inventoryBalances.onHand,
    })
    .from(inventoryBalances)
    .where(
      and(
        eq(inventoryBalances.tenantId, tenantId),
        eq(inventoryBalances.siteId, siteId),
        inArray(inventoryBalances.productId, productIds)
      )
    )
    .all();

  return new Map(balances.map(balance => [balance.productId, balance.onHand]));
}

export function getPurchaseSequentialContextInTransaction(
  db: DatabaseInstance,
  tenantId: string,
  siteId: string | null
): PurchaseSequentialContext {
  const baseConditions = [
    eq(sequentials.tenantId, tenantId),
    eq(sequentials.documentType, 'purchase'),
    eq(sites.tenantId, tenantId),
    eq(sites.isActive, true),
  ];

  if (siteId) {
    const siteScopedSequential = db
      .select({
        id: sequentials.id,
        prefix: sequentials.prefix,
        currentValue: sequentials.currentValue,
        siteId: sequentials.siteId,
        siteName: sites.name,
      })
      .from(sequentials)
      .innerJoin(sites, eq(sequentials.siteId, sites.id))
      .where(and(...baseConditions, eq(sequentials.siteId, siteId)))
      .get();

    if (siteScopedSequential) {
      return siteScopedSequential;
    }

    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PURCHASE_SEQUENTIAL_MISSING',
      message: 'No active purchase sequential is configured for the selected site',
      details: { siteId },
    });
  }

  const fallbackSiteId = resolveWriteSiteIdOrRejectMultiSite(db, tenantId, null);
  const fallbackSequential = db
    .select({
      id: sequentials.id,
      prefix: sequentials.prefix,
      currentValue: sequentials.currentValue,
      siteId: sequentials.siteId,
      siteName: sites.name,
    })
    .from(sequentials)
    .innerJoin(sites, eq(sequentials.siteId, sites.id))
    .where(
      and(...baseConditions, ...(fallbackSiteId ? [eq(sequentials.siteId, fallbackSiteId)] : []))
    )
    .orderBy(asc(sites.name))
    .get();

  if (!fallbackSequential) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PURCHASE_SEQUENTIAL_MISSING',
      message: 'No active purchase sequential is configured for the current organization',
    });
  }

  return fallbackSequential;
}

export function validateProviderInTransaction(
  db: DatabaseInstance,
  tenantId: string,
  providerId: string
) {
  const provider = db
    .select({ id: providers.id, isActive: providers.isActive })
    .from(providers)
    .where(and(eq(providers.id, providerId), eq(providers.tenantId, tenantId)))
    .get();

  if (!provider || provider.isActive === false) {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Selected provider was not found or is inactive',
    });
  }
}

// Keep the established Promise API for ordinary application callers and tests.
// OCR confirmation uses the synchronous variants inside BEGIN IMMEDIATE.
export async function getPurchaseSiteContext(
  db: DatabaseInstance,
  tenantId: string,
  preferredSiteId: string | null,
  fallbackSiteId: string
): Promise<PurchaseSiteContext> {
  return getPurchaseSiteContextInTransaction(db, tenantId, preferredSiteId, fallbackSiteId);
}

export async function getPurchaseSequentialContext(
  db: DatabaseInstance,
  tenantId: string,
  siteId: string | null
): Promise<PurchaseSequentialContext> {
  return getPurchaseSequentialContextInTransaction(db, tenantId, siteId);
}

export async function validateProvider(
  db: DatabaseInstance,
  tenantId: string,
  providerId: string
): Promise<void> {
  validateProviderInTransaction(db, tenantId, providerId);
}
