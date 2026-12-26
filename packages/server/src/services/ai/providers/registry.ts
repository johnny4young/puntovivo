/**
 * AI provider registry (Strategy + Factory).
 *
 * Single source of truth for which providers exist, which one is the
 * default, and how to look one up by id. Mirrors the
 * `services/fiscal/registry.ts` precedent — module-level singleton,
 * one factory function for callers.
 *
 * @module services/ai/providers/registry
 */
import { throwServerError } from '../../../lib/errorCodes.js';

import { anthropicProvider } from './anthropic.js';
import { ollamaProvider } from './ollama.js';
import { openaiProvider } from './openai.js';
import type { AIProvider, AIProviderId } from './types.js';

/**
 * Default provider when the tenant has not selected an override.
 * Anthropic remains the default for tool-calling reliability and
 * neutral-LATAM Spanish behavior.
 */
export const DEFAULT_PROVIDER_ID: AIProviderId = 'anthropic';

const PROVIDERS: Record<AIProviderId, AIProvider> = {
  anthropic: anthropicProvider,
  openai: openaiProvider,
  ollama: ollamaProvider,
};

/**
 * Resolve a provider by id, falling back to the default when no id is
 * supplied. Throws `AI_PROVIDER_ERROR` for an unknown id (defensive —
 * Zod validation on the tRPC input should reject unknown ids first).
 */
export function getProvider(id?: AIProviderId | null): AIProvider {
  const resolved = id ?? DEFAULT_PROVIDER_ID;
  const provider = PROVIDERS[resolved];
  if (!provider) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'AI_PROVIDER_ERROR',
      message: `Unknown AI provider: ${resolved}`,
    });
  }
  return provider;
}

/** A retiring model counts as retired from its announced date, in UTC. */
export function isRetiredModel(provider: AIProvider, modelId: string, now: Date): boolean {
  if (provider.retiredModelIds?.includes(modelId)) return true;
  const { retiringModels } = provider;
  return (
    retiringModels !== undefined &&
    Object.hasOwn(retiringModels, modelId) &&
    retiringModels[modelId]! <= now.toISOString().slice(0, 10)
  );
}

/** Model ids usable at `now`; undefined when the provider has no list (Ollama). */
export function availableModelIds(provider: AIProvider, now: Date): readonly string[] | undefined {
  return provider.supportedModelIds?.filter(id => !isRetiredModel(provider, id, now));
}

export interface ProviderListing {
  id: AIProviderId;
  defaultModelId: string;
  supportedModelIds?: readonly string[] | undefined;
  retiringModels?: Readonly<Record<string, string>> | undefined;
}

export function listProviders(now: Date = new Date()): ReadonlyArray<ProviderListing> {
  return (Object.keys(PROVIDERS) as AIProviderId[]).map(id => {
    const provider = PROVIDERS[id];
    const supportedModelIds = availableModelIds(provider, now);
    const retiring = Object.entries(provider.retiringModels ?? {}).filter(([modelId]) =>
      supportedModelIds?.includes(modelId)
    );
    return {
      id,
      defaultModelId: provider.defaultModelId,
      ...(supportedModelIds ? { supportedModelIds } : {}),
      ...(retiring.length > 0 ? { retiringModels: Object.fromEntries(retiring) } : {}),
    };
  });
}
