import { generateObject, generateText, tool } from 'ai';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { z } from 'zod';

import { openaiProvider } from './openai.js';

/** Stub the network with one Responses API answer and record what was sent. */
async function stubResponses(modelId: string, text: string) {
  vi.stubEnv('OPENAI_API_KEY', 'test-key');
  const fetchMock = vi.fn(async (_url: unknown, _init?: RequestInit) =>
    Response.json({
      id: 'resp_test',
      object: 'response',
      created_at: 1_798_000_000,
      status: 'completed',
      model: modelId,
      output: [
        {
          type: 'message',
          id: 'msg_test',
          role: 'assistant',
          status: 'completed',
          content: [{ type: 'output_text', text, annotations: [] }],
        },
      ],
      usage: {
        input_tokens: 2000,
        input_tokens_details: { cached_tokens: 500, cache_write_tokens: 1000 },
        output_tokens: 2,
        output_tokens_details: { reasoning_tokens: 0 },
      },
    })
  );
  vi.stubGlobal('fetch', fetchMock);
  await openaiProvider.ensureReady!();
  return () => {
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(String(url)).toMatch(/\/v1\/responses$/);
    return JSON.parse(String(init!.body)) as Record<string, unknown>;
  };
}

describe('ai/providers/openai', () => {
  describe('razonamiento', () => {
    afterEach(() => {
      vi.unstubAllGlobals();
      vi.unstubAllEnvs();
    });

    const callWithTool = (modelId: string) =>
      generateText({
        model: openaiProvider.languageModel(modelId),
        prompt: 'ping',
        maxOutputTokens: 32,
        maxRetries: 0,
        tools: {
          lookup: tool({ description: 'lookup', inputSchema: z.object({ q: z.string() }) }),
        },
      });

    it('apaga el razonamiento de gpt-6-luna y conserva las herramientas', async () => {
      const sentBody = await stubResponses('gpt-6-luna', 'pong');
      const { usage, warnings } = await callWithTool('gpt-6-luna');
      expect(sentBody()).toMatchObject({
        model: 'gpt-6-luna',
        max_output_tokens: 32,
        reasoning: { effort: 'none' },
        tools: [{ type: 'function', name: 'lookup' }],
      });
      expect(warnings ?? []).toEqual([]);
      expect(usage.inputTokenDetails).toMatchObject({
        noCacheTokens: 500,
        cacheReadTokens: 500,
        cacheWriteTokens: 1000,
      });
    });

    it('lee una imagen con gpt-6-luna sin razonamiento y con el esquema pedido', async () => {
      const sentBody = await stubResponses('gpt-6-luna', '{"total":12}');
      const { object, warnings } = await generateObject({
        model: openaiProvider.visionModel!('gpt-6-luna'),
        schema: z.object({ total: z.number() }),
        maxRetries: 0,
        messages: [
          {
            role: 'user',
            content: [
              { type: 'text', text: 'total?' },
              { type: 'file', data: new Uint8Array([137, 80, 78, 71]), mediaType: 'image/png' },
            ],
          },
        ],
      });
      expect(object).toEqual({ total: 12 });
      expect(warnings ?? []).toEqual([]);
      const body = sentBody();
      expect(body).toMatchObject({
        reasoning: { effort: 'none' },
        text: { format: { type: 'json_schema' } },
      });
      expect(JSON.stringify(body.input)).toContain('data:image/png;base64,');
    });

    // The SDK warns when a model without reasoning receives the option.
    it('no envía la opción a gpt-4.1, que no razona', async () => {
      const sentBody = await stubResponses('gpt-4.1', 'pong');
      const { warnings } = await callWithTool('gpt-4.1');
      expect(sentBody()).not.toHaveProperty('reasoning');
      expect(warnings ?? []).toEqual([]);
    });
  });

  describe('pricing.calculateCostUsd', () => {
    it.each([
      // [input, output, cacheRead, cacheWrite], USD.
      ['tramo corto', [100_000, 10_000, 20_000, 10_000], 0.01 + 0.005 + 0.0002 + 0.00125],
      ['límite exacto de 272.000', [200_000, 0, 60_000, 12_000], 0.02 + 0.0006 + 0.0015],
      ['un token sobre el límite', [200_001, 0, 60_000, 12_000], 0.0400002 + 0.0012 + 0.003],
      ['tramo largo', [300_000, 10_000, 20_000, 10_000], 0.06 + 0.0075 + 0.0004 + 0.0025],
    ] as const)('cobra gpt-6-luna según el tamaño del prompt: %s', (_name, tokens, expected) => {
      const [inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens] = tokens;
      const cost = openaiProvider.pricing.calculateCostUsd('gpt-6-luna', {
        inputTokens,
        outputTokens,
        cacheReadTokens,
        cacheWriteTokens,
      });
      expect(cost).toBeCloseTo(expected, 9);
    });

    it('computes gpt-4.1-mini cost from input + output tokens', () => {
      // 1M input → 1M/1e6 * $0.40 = $0.40
      // 0.5M output → 0.5M/1e6 * $1.60 = $0.80
      // Total = $1.20
      const cost = openaiProvider.pricing.calculateCostUsd('gpt-4.1-mini', {
        inputTokens: 1_000_000,
        outputTokens: 500_000,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
      });
      expect(cost).toBeCloseTo(1.2, 6);
    });

    it('separates gpt-4.1-mini cache-read and cache-write at the published prices', () => {
      // 1M cache-read → $0.10
      // 1M cache-write → $0.40 (same as input — no separate write surcharge)
      const cost = openaiProvider.pricing.calculateCostUsd('gpt-4.1-mini', {
        inputTokens: 0,
        outputTokens: 0,
        cacheReadTokens: 1_000_000,
        cacheWriteTokens: 1_000_000,
      });
      expect(cost).toBeCloseTo(0.1 + 0.4, 6);
    });

    it('computes gpt-4o-mini cost (operator override path — cheapest)', () => {
      // 1M input → $0.15
      // 0.5M output → $0.30
      // Total = $0.45
      const cost = openaiProvider.pricing.calculateCostUsd('gpt-4o-mini', {
        inputTokens: 1_000_000,
        outputTokens: 500_000,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
      });
      expect(cost).toBeCloseTo(0.45, 6);
    });

    it('computes gpt-4o cost (operator override path — production flagship)', () => {
      // 1M input → $2.50
      // 0.5M output → $5.00
      // Total = $7.50
      const cost = openaiProvider.pricing.calculateCostUsd('gpt-4o', {
        inputTokens: 1_000_000,
        outputTokens: 500_000,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
      });
      expect(cost).toBeCloseTo(7.5, 6);
    });

    it('computes gpt-4.1 cost (operator override path — premium 4.1)', () => {
      // 1M input → $2.00
      // 1M output → $8.00
      // Total = $10.00
      const cost = openaiProvider.pricing.calculateCostUsd('gpt-4.1', {
        inputTokens: 1_000_000,
        outputTokens: 1_000_000,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
      });
      expect(cost).toBeCloseTo(10, 6);
    });

    it('bills an unknown model id at the highest known tier instead of cheap gpt-4.1-mini', () => {
      // Highest tier in PRICING_TABLE is gpt-4o ($2.50 input / $10.00 output).
      const cost = openaiProvider.pricing.calculateCostUsd('gpt-future-9000', {
        inputTokens: 1_000_000,
        outputTokens: 1_000_000,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
      });
      expect(cost).toBeCloseTo(2.5 + 10, 6);
    });

    it('advertises only chat models in supportedModelIds (excluding embeddings)', () => {
      expect(openaiProvider.supportedModelIds).toContain('gpt-6-luna');
      expect(openaiProvider.supportedModelIds).toContain('gpt-4.1-mini');
      expect(openaiProvider.supportedModelIds).toContain('gpt-4o');
      expect(openaiProvider.supportedModelIds).not.toContain('text-embedding-3-small');
      expect(openaiProvider.supportedModelIds).not.toContain('text-embedding-3-large');
    });
  });

  describe('cacheControlForSystemPrompt', () => {
    it('returns undefined (OpenAI auto-caches prompts >= 1024 tokens server-side)', () => {
      expect(openaiProvider.cacheControlForSystemPrompt()).toBeUndefined();
    });
  });

  describe('isConfigured', () => {
    it('reads OPENAI_API_KEY from process.env', () => {
      const original = process.env.OPENAI_API_KEY;
      try {
        process.env.OPENAI_API_KEY = '';
        expect(openaiProvider.isConfigured()).toBe(false);
        process.env.OPENAI_API_KEY = '   ';
        expect(openaiProvider.isConfigured()).toBe(false);
        process.env.OPENAI_API_KEY = 'sk-test';
        expect(openaiProvider.isConfigured()).toBe(true);
      } finally {
        if (original === undefined) {
          delete process.env.OPENAI_API_KEY;
        } else {
          process.env.OPENAI_API_KEY = original;
        }
      }
    });
  });

  describe('defaultModelId', () => {
    it('es gpt-6-luna', () => {
      expect(openaiProvider.defaultModelId).toBe('gpt-6-luna');
    });
  });

  describe('embeddingModel', () => {
    // OpenAI provider activated `embeddingModel(modelId)` so
    // semantic product search and auto-categorize can consume the
    // OpenAI embeddings endpoint via the AI SDK. Anthropic leaves it
    // undefined;  slice 2 activated Ollama with its own
    // default.
    it('is implemented and returns a model factory', async () => {
      await openaiProvider.ensureReady?.();
      expect(openaiProvider.embeddingModel).toBeDefined();
      expect(typeof openaiProvider.embeddingModel).toBe('function');
      const model = openaiProvider.embeddingModel?.('text-embedding-3-small');
      expect(model).toBeDefined();
    });

    it('advertises text-embedding-3-small as the canonical embedding model id ( slice 2 contract)', () => {
      expect(openaiProvider.defaultEmbeddingModelId).toBe('text-embedding-3-small');
    });
  });

  describe('transcriptionModel ( slice 1)', () => {
    it('is implemented and returns a TranscriptionModelV4 factory', async () => {
      await openaiProvider.ensureReady?.();
      expect(openaiProvider.transcriptionModel).toBeDefined();
      expect(typeof openaiProvider.transcriptionModel).toBe('function');
      const model = openaiProvider.transcriptionModel?.('whisper-1');
      expect(model).toBeDefined();
    });

    it('advertises whisper-1 as the canonical transcription model id', () => {
      expect(openaiProvider.defaultTranscriptionModelId).toBe('whisper-1');
    });

    it('publishes per-minute pricing for the supported Whisper variants', () => {
      const pricing = openaiProvider.transcriptionPricing;
      expect(pricing).toBeDefined();
      expect(pricing?.['whisper-1']?.perMinuteUsd).toBe(0.006);
      expect(pricing?.['gpt-4o-mini-transcribe']?.perMinuteUsd).toBe(0.003);
      expect(pricing?.['gpt-4o-transcribe']?.perMinuteUsd).toBe(0.006);
    });

    it('60s of whisper-1 audio costs $0.006', () => {
      const perMinute = openaiProvider.transcriptionPricing?.['whisper-1']?.perMinuteUsd ?? 0;
      const audioSeconds = 60;
      const cost = (audioSeconds / 60) * perMinute;
      expect(cost).toBeCloseTo(0.006, 6);
    });
  });
});
