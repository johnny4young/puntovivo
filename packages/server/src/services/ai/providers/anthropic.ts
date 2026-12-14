/**
 * Anthropic provider implementation.
 *
 * Wraps `@ai-sdk/anthropic` with Puntovivo's pricing table + prompt-
 * cache helper. The SDK reads the API key from `ANTHROPIC_API_KEY`
 * automatically; `isConfigured()` guards every call site.
 *
 * @module services/ai/providers/anthropic
 */
import type { LanguageModelV4 } from '@ai-sdk/provider';

import { createModuleLogger } from '../../../logging/logger.js';
import type { AIProvider, ModelPricing, ProviderPricing, TokenUsage } from './types.js';

const logger = createModuleLogger('ai.providers.anthropic');

let loadedAnthropicSdk: typeof import('@ai-sdk/anthropic') | null = null;
let anthropicSdkPromise: Promise<typeof import('@ai-sdk/anthropic')> | null = null;

async function ensureAnthropicSdk(): Promise<void> {
  if (loadedAnthropicSdk) return;
  anthropicSdkPromise ??= import('@ai-sdk/anthropic');
  loadedAnthropicSdk = await anthropicSdkPromise;
}

function requireAnthropicSdk(): typeof import('@ai-sdk/anthropic') {
  if (!loadedAnthropicSdk) {
    throw new Error('Anthropic SDK not loaded; await provider.ensureReady() first');
  }
  return loadedAnthropicSdk;
}

/**
 * USD per 1M tokens. Default ships as `claude-haiku-5-5` (adaptive thinking
 * enabled by default; tiered prompt pricing at 100k prompt tokens).
 */
const HAIKU_5_5_SHORT_PROMPT_LIMIT = 100_000;
const HAIKU_5_5_SHORT_PRICING: ModelPricing = {
  input: 0.1,
  output: 0.5,
  cacheRead: 0.01,
  cacheWrite: 0.125,
};
const HAIKU_5_5_LONG_PRICING: ModelPricing = {
  input: 0.5,
  output: 2.5,
  cacheRead: 0.05,
  cacheWrite: 0.625,
};

const PRICING_TABLE: Readonly<Record<string, ModelPricing>> = {
  // Haiku 5.5 — default. Table exposes the upper prompt tier as conservative cap;
  // calculateCostUsd applies the 100k-token tier split dynamically.
  'claude-haiku-5-5': HAIKU_5_5_LONG_PRICING,
  // Haiku 4.5 — previous generation, still active.
  'claude-haiku-4-5': { input: 1, output: 5, cacheRead: 0.1, cacheWrite: 1.25 },
  'claude-haiku-4-5-20251001': { input: 1, output: 5, cacheRead: 0.1, cacheWrite: 1.25 },
  // Sonnet family.
  'claude-sonnet-5-5': { input: 2, output: 10, cacheRead: 0.2, cacheWrite: 2.5 },
  'claude-sonnet-4-6': { input: 3, output: 15, cacheRead: 0.3, cacheWrite: 3.75 },
  'claude-sonnet-4-5': { input: 3, output: 15, cacheRead: 0.3, cacheWrite: 3.75 },
  // Opus family. Opus 4.5 retires on 2027-01-22.
  'claude-opus-5-5': { input: 4, output: 20, cacheRead: 0.4, cacheWrite: 5 },
  'claude-opus-5': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
  'claude-opus-4-8': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
  'claude-opus-4-7': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
  'claude-opus-4-6': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
  'claude-opus-4-5': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
  'claude-opus-4-5-20251101': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
};

const DEFAULT_MODEL_ID = 'claude-haiku-5-5';

export const RETIRED_ANTHROPIC_MODEL_IDS = [
  'claude-sonnet-4-5-20250929',
  'claude-opus-4-1',
  'claude-opus-4-1-20250805',
] as const;

const RETIRING_ANTHROPIC_MODELS: Readonly<Record<string, string>> = {
  'claude-opus-4-5': '2027-01-22',
  'claude-opus-4-5-20251101': '2027-01-22',
};

const SUPPORTED_ANTHROPIC_MODEL_IDS: readonly string[] = Object.keys(PRICING_TABLE);

const MOST_EXPENSIVE_PRICING: ModelPricing = Object.values(PRICING_TABLE).reduce(
  (max, row) => ({
    input: Math.max(max.input, row.input),
    output: Math.max(max.output, row.output),
    cacheRead: Math.max(max.cacheRead, row.cacheRead),
    cacheWrite: Math.max(max.cacheWrite, row.cacheWrite),
  }),
  { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }
);

/**
 * Resolve pricing for a known Anthropic model id, applying Haiku 5.5 prompt
 * length tiers. Unknown ids bill at the highest known tier with a warning so
 * budget enforcement never under-reports spend.
 */
function assertValidTokenUsage(usage: TokenUsage): void {
  for (const value of [
    usage.inputTokens,
    usage.outputTokens,
    usage.cacheReadTokens,
    usage.cacheWriteTokens,
  ]) {
    if (!Number.isFinite(value) || value < 0) {
      throw new RangeError(`Invalid Anthropic token usage count: ${String(value)}`);
    }
  }
}

function resolvePricingRow(modelId: string, usage: TokenUsage): ModelPricing {
  if (modelId === 'claude-haiku-5-5') {
    const promptTokens = usage.inputTokens + usage.cacheReadTokens + usage.cacheWriteTokens;
    return promptTokens <= HAIKU_5_5_SHORT_PROMPT_LIMIT
      ? HAIKU_5_5_SHORT_PRICING
      : HAIKU_5_5_LONG_PRICING;
  }
  if (Object.hasOwn(PRICING_TABLE, modelId)) {
    return PRICING_TABLE[modelId]!;
  }

  logger.warn(
    { provider: 'anthropic', modelId, fallbackPricing: MOST_EXPENSIVE_PRICING },
    'Unknown Anthropic model id reached cost settlement; billing at highest known tier'
  );
  return MOST_EXPENSIVE_PRICING;
}

const PRICING: ProviderPricing = {
  models: PRICING_TABLE,
  calculateCostUsd(modelId: string, usage: TokenUsage): number {
    assertValidTokenUsage(usage);
    const row = resolvePricingRow(modelId, usage);
    return (
      (usage.inputTokens / 1_000_000) * row.input +
      (usage.outputTokens / 1_000_000) * row.output +
      (usage.cacheReadTokens / 1_000_000) * row.cacheRead +
      (usage.cacheWriteTokens / 1_000_000) * row.cacheWrite
    );
  },
};

export const anthropicProvider: AIProvider = {
  id: 'anthropic',
  defaultModelId: DEFAULT_MODEL_ID,
  supportedModelIds: SUPPORTED_ANTHROPIC_MODEL_IDS,
  retiringModels: RETIRING_ANTHROPIC_MODELS,
  retiredModelIds: RETIRED_ANTHROPIC_MODEL_IDS,
  pricing: PRICING,

  isConfigured(): boolean {
    return Boolean(process.env.ANTHROPIC_API_KEY?.trim());
  },

  ensureReady(): Promise<void> {
    return ensureAnthropicSdk();
  },

  languageModel(modelId: string): LanguageModelV4 {
    return requireAnthropicSdk().anthropic(modelId);
  },

  // every Claude 3+ language model supports image content in
  // user messages, so the vision factory routes through the same SDK
  // entry point as `languageModel`. Capability advertised so the UI +
  // service layer can gate on `provider.visionModel` rather than
  // guessing per provider id.
  visionModel(modelId: string): LanguageModelV4 {
    return requireAnthropicSdk().anthropic(modelId);
  },

  cacheControlForSystemPrompt(): Record<string, unknown> {
    // Anthropic ephemeral cache: 5-minute TTL, ~90% cost reduction on
    // the cached portion of subsequent calls. The provider applies
    // this to the system prompt by default; per-message cache markers
    // can be added by callers in  +  if they want to
    // cache reusable scaffolding.
    return { anthropic: { cacheControl: { type: 'ephemeral' } } };
  },
};
