/**
 * Pricing-table lookup shared by the remote providers.
 *
 * @module services/ai/providers/pricing
 */
import { createModuleLogger } from '../../../logging/logger.js';
import type { AIProviderId, ModelPricing } from './types.js';

const logger = createModuleLogger('ai.providers.pricing');

/** Per-field maximum of a pricing table: the rate an unknown model id is billed at. */
export function highestPricing(table: Readonly<Record<string, ModelPricing>>): ModelPricing {
  return Object.values(table).reduce(
    (max, row) => ({
      input: Math.max(max.input, row.input),
      output: Math.max(max.output, row.output),
      cacheRead: Math.max(max.cacheRead, row.cacheRead),
      cacheWrite: Math.max(max.cacheWrite, row.cacheWrite),
    }),
    { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }
  );
}

/**
 * The row for a known model id, else `highest` with a warning. Stored settings
 * already resolve unknown ids to the default, so this only guards a caller
 * that passes its own id: it can never under-report spend against the budget.
 */
export function knownPricingOrHighest(
  providerId: AIProviderId,
  table: Readonly<Record<string, ModelPricing>>,
  highest: ModelPricing,
  modelId: string
): ModelPricing {
  if (Object.hasOwn(table, modelId)) {
    return table[modelId]!;
  }
  logger.warn(
    { provider: providerId, modelId, fallbackPricing: highest },
    'Unknown model id reached cost settlement; billing at the highest known rate'
  );
  return highest;
}
