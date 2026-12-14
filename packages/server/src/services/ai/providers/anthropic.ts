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

import { highestPricing, knownPricingOrHighest } from './pricing.js';
import type { AIProvider, ModelPricing, ProviderPricing, TokenUsage } from './types.js';

type AnthropicRuntime = typeof import('@ai-sdk/anthropic') & {
  ai: Pick<typeof import('ai'), 'defaultSettingsMiddleware' | 'wrapLanguageModel'>;
};

let loadedAnthropicSdk: AnthropicRuntime | null = null;
let anthropicSdkPromise: Promise<AnthropicRuntime> | null = null;

async function ensureAnthropicSdk(): Promise<void> {
  if (loadedAnthropicSdk) return;
  anthropicSdkPromise ??= Promise.all([import('@ai-sdk/anthropic'), import('ai')]).then(
    ([sdk, ai]) => ({ ...sdk, ai })
  );
  loadedAnthropicSdk = await anthropicSdkPromise;
}

function requireAnthropicSdk(): AnthropicRuntime {
  if (!loadedAnthropicSdk) {
    throw new Error('Anthropic SDK not loaded; await provider.ensureReady() first');
  }
  return loadedAnthropicSdk;
}

/**
 * USD per 1M tokens. Default ships as `claude-haiku-5-5` (tiered pricing at
 * 100k prompt tokens).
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
  // Haiku 5.5 — default. The row is the upper prompt tier, the conservative
  // cap; calculateCostUsd applies the tier for the actual prompt length.
  'claude-haiku-5-5': HAIKU_5_5_LONG_PRICING,
  'claude-haiku-4-5': { input: 1, output: 5, cacheRead: 0.1, cacheWrite: 1.25 },
  'claude-haiku-4-5-20251001': { input: 1, output: 5, cacheRead: 0.1, cacheWrite: 1.25 },
  // Sonnet 5.5 and Opus 5.5 read the cache at 0.05x input, not 0.1x.
  'claude-sonnet-5-5': { input: 2, output: 10, cacheRead: 0.1, cacheWrite: 2.5 },
  'claude-sonnet-5': { input: 2, output: 10, cacheRead: 0.2, cacheWrite: 2.5 },
  'claude-sonnet-4-6': { input: 3, output: 15, cacheRead: 0.3, cacheWrite: 3.75 },
  'claude-opus-5-5': { input: 4, output: 20, cacheRead: 0.2, cacheWrite: 5 },
  'claude-opus-5': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
  'claude-opus-4-8': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
  'claude-opus-4-7': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
  'claude-opus-4-6': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
  'claude-opus-4-5': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
  'claude-opus-4-5-20251101': { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 },
  'claude-fable-5-2': { input: 8, output: 40, cacheRead: 0.2, cacheWrite: 10 },
  'claude-fable-5-1': { input: 10, output: 50, cacheRead: 0.25, cacheWrite: 12.5 },
  'claude-fable-5': { input: 10, output: 50, cacheRead: 1, cacheWrite: 12.5 },
};

const DEFAULT_MODEL_ID = 'claude-haiku-5-5';

// Retired on the Claude API per Anthropic's model deprecations page, plus the
// undated aliases of those snapshots.
export const RETIRED_ANTHROPIC_MODEL_IDS = [
  'claude-sonnet-4-5',
  'claude-sonnet-4-5-20250929',
  'claude-opus-4-1',
  'claude-opus-4-1-20250805',
  'claude-opus-4-0',
  'claude-opus-4-20250514',
  'claude-sonnet-4-0',
  'claude-sonnet-4-20250514',
  'claude-3-7-sonnet-20250219',
  'claude-3-5-haiku-20241022',
  'claude-3-haiku-20240307',
  'claude-3-5-sonnet-20240620',
  'claude-3-5-sonnet-20241022',
  'claude-3-opus-20240229',
  'claude-3-sonnet-20240229',
  'claude-2.1',
  'claude-2.0',
] as const;

const RETIRING_ANTHROPIC_MODELS: Readonly<Record<string, string>> = {
  'claude-opus-4-5': '2027-01-22',
  'claude-opus-4-5-20251101': '2027-01-22',
};

const SUPPORTED_ANTHROPIC_MODEL_IDS: readonly string[] = Object.keys(PRICING_TABLE);

const HIGHEST_PRICING = highestPricing(PRICING_TABLE);

function resolvePricingRow(modelId: string, usage: TokenUsage): ModelPricing {
  if (modelId === 'claude-haiku-5-5') {
    // The prompt length counts every input token, cache reads and writes included.
    const promptTokens = usage.inputTokens + usage.cacheReadTokens + usage.cacheWriteTokens;
    return promptTokens <= HAIKU_5_5_SHORT_PROMPT_LIMIT
      ? HAIKU_5_5_SHORT_PRICING
      : HAIKU_5_5_LONG_PRICING;
  }
  return knownPricingOrHighest('anthropic', PRICING_TABLE, HIGHEST_PRICING, modelId);
}

const PRICING: ProviderPricing = {
  models: PRICING_TABLE,
  calculateCostUsd(modelId: string, usage: TokenUsage): number {
    const row = resolvePricingRow(modelId, usage);
    return (
      (usage.inputTokens / 1_000_000) * row.input +
      (usage.outputTokens / 1_000_000) * row.output +
      (usage.cacheReadTokens / 1_000_000) * row.cacheRead +
      (usage.cacheWriteTokens / 1_000_000) * row.cacheWrite
    );
  },
};

/**
 * Haiku 5.5 thinks by default and thinking counts toward `max_tokens`, so a
 * short cap could end before any text. Add only ids that accept `disabled`:
 * https://platform.claude.com/docs/en/build-with-claude/thinking
 */
const THINKING_OFF_MODEL_IDS: readonly string[] = ['claude-haiku-5-5'];

function chatModel(modelId: string): LanguageModelV4 {
  const { anthropic, ai } = requireAnthropicSdk();
  const model = anthropic(modelId);
  if (!THINKING_OFF_MODEL_IDS.includes(modelId)) return model;
  return ai.wrapLanguageModel({
    model,
    middleware: ai.defaultSettingsMiddleware({
      settings: { providerOptions: { anthropic: { thinking: { type: 'disabled' } } } },
    }),
  });
}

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
    return chatModel(modelId);
  },

  // every Claude 3+ language model supports image content in
  // user messages, so the vision factory routes through the same SDK
  // entry point as `languageModel`. Capability advertised so the UI +
  // service layer can gate on `provider.visionModel` rather than
  // guessing per provider id.
  visionModel(modelId: string): LanguageModelV4 {
    return chatModel(modelId);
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
