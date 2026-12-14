/**
 * OpenAI provider (chat).
 *
 * Activated as a fallback for Anthropic so the operator has a working
 * second provider while Anthropic billing reconciliation drags. The
 * Strategy / Factory abstraction shipped in  was designed for
 * exactly this — adding a real provider is a single file plus tests.
 *
 * adds `embeddingModel(modelId)` and the embedding pricing
 * rows so semantic product search can use OpenAI
 * `text-embedding-3-small` by default.
 *
 * Pricing source: https://platform.openai.com/docs/pricing
 * Verified: 2026-04-30 via WebSearch (OpenAI does not allow direct
 * scrape; cross-checked against pricepertoken, openrouter, livechat
 * calculator, inworld). Update PRICING_TABLE when OpenAI publishes
 * new model snapshots.
 *
 * @module services/ai/providers/openai
 */
import type { LanguageModelV4, EmbeddingModelV4, TranscriptionModelV4 } from '@ai-sdk/provider';

import { createModuleLogger } from '../../../logging/logger.js';
import type { AIProvider, ModelPricing, ProviderPricing, TokenUsage } from './types.js';

const logger = createModuleLogger('ai.providers.openai');

let loadedOpenAiSdk: typeof import('@ai-sdk/openai') | null = null;
let openAiSdkPromise: Promise<typeof import('@ai-sdk/openai')> | null = null;

async function ensureOpenAiSdk(): Promise<void> {
  if (loadedOpenAiSdk) return;
  openAiSdkPromise ??= import('@ai-sdk/openai');
  loadedOpenAiSdk = await openAiSdkPromise;
}

function requireOpenAiSdk(): typeof import('@ai-sdk/openai') {
  if (!loadedOpenAiSdk) {
    throw new Error('OpenAI SDK not loaded; await provider.ensureReady() first');
  }
  return loadedOpenAiSdk;
}

/**
 * slice 1 — Whisper transcription pricing (USD per minute of
 * audio). Verified 2026-05-12 via WebSearch — `whisper-1` is
 * $0.006/min, the `gpt-4o-mini-transcribe` family is $0.003/min audio
 * input + token output (we track audio cost only; output-token cost
 * stays in PRICING_TABLE for any caller that switches to a model that
 * also generates text), and `gpt-4o-transcribe` is $0.006/min.
 */
const TRANSCRIPTION_PRICING: Readonly<Record<string, { perMinuteUsd: number }>> = {
  'whisper-1': { perMinuteUsd: 0.006 },
  'gpt-4o-mini-transcribe': { perMinuteUsd: 0.003 },
  'gpt-4o-transcribe': { perMinuteUsd: 0.006 },
  'gpt-4o-transcribe-diarize': { perMinuteUsd: 0.006 },
};

const FALLBACK_TRANSCRIPTION_MODEL_ID = 'whisper-1';

/**
 * USD per 1M tokens. Default ships as `gpt-4.1-mini` — sweet spot
 * quality / cost for the co-pilot tool-calling pipeline; better than
 * `gpt-4o-mini` in multi-step agentic loops and SQL generation, still
 * ~87% cheaper per output token than Anthropic Sonnet 4.6. Operators
 * with a tighter budget can override down to `gpt-4o-mini` per tenant
 * via the AI Settings card; operators wanting premium quality can
 * override up to `gpt-4o` or `gpt-4.1`.
 *
 * Cache semantics: OpenAI auto-caches prompts >= 1024 tokens
 * server-side and bills the cached portion at a discount (50% off for
 * the gpt-4o family, 75% off for the gpt-4.1 family). There is no
 * separate cache-write surcharge (contrast with Anthropic), so
 * `cacheWrite` mirrors `input`.
 */
const PRICING_TABLE: Readonly<Record<string, ModelPricing>> = {
  // gpt-4.1-mini — DEFAULT. $0.40 / $1.60 / cached $0.10.
  'gpt-4.1-mini': { input: 0.4, output: 1.6, cacheRead: 0.1, cacheWrite: 0.4 },
  'gpt-4.1-mini-2025-04-14': { input: 0.4, output: 1.6, cacheRead: 0.1, cacheWrite: 0.4 },
  // gpt-4.1 — premium 4.1 family. $2.00 / $8.00 / cached $0.50.
  'gpt-4.1': { input: 2, output: 8, cacheRead: 0.5, cacheWrite: 2 },
  'gpt-4.1-2025-04-14': { input: 2, output: 8, cacheRead: 0.5, cacheWrite: 2 },
  // gpt-4o — production-stable flagship. $2.50 / $10.00 / cached $1.25.
  'gpt-4o': { input: 2.5, output: 10, cacheRead: 1.25, cacheWrite: 2.5 },
  'gpt-4o-2024-08-06': { input: 2.5, output: 10, cacheRead: 1.25, cacheWrite: 2.5 },
  // gpt-4o-mini — cheapest tier. $0.15 / $0.60 / cached $0.075. Lower
  // tool-calling fidelity than gpt-4.1-mini; offered as override only.
  'gpt-4o-mini': { input: 0.15, output: 0.6, cacheRead: 0.075, cacheWrite: 0.15 },
  'gpt-4o-mini-2024-07-18': { input: 0.15, output: 0.6, cacheRead: 0.075, cacheWrite: 0.15 },
  // embedding models. text-embedding-3-small is the default
  // (cheap, 1536 dims, multilingual including Spanish); -large
  // available for tenants that want higher accuracy at 3x the cost.
  // Output tokens are zero for embedding models; cost rolls through
  // input only.
  'text-embedding-3-small': { input: 0.02, output: 0, cacheRead: 0.02, cacheWrite: 0.02 },
  'text-embedding-3-large': { input: 0.13, output: 0, cacheRead: 0.13, cacheWrite: 0.13 },
};

const DEFAULT_MODEL_ID = 'gpt-4.1-mini';

const SUPPORTED_OPENAI_CHAT_MODEL_IDS: readonly string[] = Object.keys(PRICING_TABLE).filter(
  id => !id.startsWith('text-embedding-')
);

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
 * Resolve pricing for a known OpenAI model id. Unknown ids bill at the
 * highest known tier with a warning so budget caps never under-report spend.
 */
function assertValidTokenUsage(usage: TokenUsage): void {
  for (const value of [
    usage.inputTokens,
    usage.outputTokens,
    usage.cacheReadTokens,
    usage.cacheWriteTokens,
  ]) {
    if (!Number.isFinite(value) || value < 0) {
      throw new RangeError(`Invalid OpenAI token usage count: ${String(value)}`);
    }
  }
}

function resolvePricingRow(modelId: string): ModelPricing {
  if (Object.hasOwn(PRICING_TABLE, modelId)) {
    return PRICING_TABLE[modelId]!;
  }

  logger.warn(
    { provider: 'openai', modelId, fallbackPricing: MOST_EXPENSIVE_PRICING },
    'Unknown OpenAI model id reached cost settlement; billing at highest known tier'
  );
  return MOST_EXPENSIVE_PRICING;
}

const PRICING: ProviderPricing = {
  models: PRICING_TABLE,
  calculateCostUsd(modelId: string, usage: TokenUsage): number {
    assertValidTokenUsage(usage);
    const row = resolvePricingRow(modelId);
    return (
      (usage.inputTokens / 1_000_000) * row.input +
      (usage.outputTokens / 1_000_000) * row.output +
      (usage.cacheReadTokens / 1_000_000) * row.cacheRead +
      (usage.cacheWriteTokens / 1_000_000) * row.cacheWrite
    );
  },
};

export const openaiProvider: AIProvider = {
  id: 'openai',
  defaultModelId: DEFAULT_MODEL_ID,
  supportedModelIds: SUPPORTED_OPENAI_CHAT_MODEL_IDS,
  // slice 2 — per-provider default for the embedding pipeline
  // resolver (services/ai/embeddings.ts::embedTexts). Matches the
  // hardcoded `DEFAULT_EMBEDDING_MODEL`  shipped, just sourced
  // from the provider so Ollama can advertise its own default.
  defaultEmbeddingModelId: 'text-embedding-3-small',
  pricing: PRICING,

  isConfigured(): boolean {
    return Boolean(process.env.OPENAI_API_KEY?.trim());
  },

  ensureReady(): Promise<void> {
    return ensureOpenAiSdk();
  },

  languageModel(modelId: string): LanguageModelV4 {
    return requireOpenAiSdk().openai(modelId);
  },

  cacheControlForSystemPrompt(): undefined {
    // OpenAI auto-caches prompts >= 1024 tokens server-side; no
    // providerOptions need to be threaded into generateText().
    return undefined;
  },

  // semantic product search + auto-categorize.
  embeddingModel(modelId: string): EmbeddingModelV4 {
    return requireOpenAiSdk().openai.embedding(modelId);
  },

  // gpt-4o family + gpt-4.1 family + gpt-4o-mini accept
  // image content in user messages. Capability hint advertised so the
  // service layer can short-circuit when a future provider lacks it.
  visionModel(modelId: string): LanguageModelV4 {
    return requireOpenAiSdk().openai(modelId);
  },

  // Whisper-style audio transcription routed through the AI SDK. The
  // language-model override does not select a transcription model; keep
  // `whisper-1` until a dedicated, priced setting is available.
  defaultTranscriptionModelId: FALLBACK_TRANSCRIPTION_MODEL_ID,
  transcriptionPricing: TRANSCRIPTION_PRICING,
  transcriptionModel(modelId: string): TranscriptionModelV4 {
    return requireOpenAiSdk().openai.transcription(modelId);
  },
};
