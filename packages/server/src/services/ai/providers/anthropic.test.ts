import { generateText } from 'ai';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { anthropicProvider } from './anthropic.js';

/** Run one real-SDK call against a stubbed network and return what was sent. */
async function sentRequest(modelId: string, kind: 'languageModel' | 'visionModel') {
  vi.stubEnv('ANTHROPIC_API_KEY', 'test-key');
  const fetchMock = vi.fn(async (_url: unknown, _init?: RequestInit) =>
    Response.json({
      type: 'message',
      id: 'msg_test',
      model: modelId,
      role: 'assistant',
      content: [{ type: 'text', text: 'pong' }],
      stop_reason: 'end_turn',
      usage: { input_tokens: 10, output_tokens: 2 },
    })
  );
  vi.stubGlobal('fetch', fetchMock);
  await anthropicProvider.ensureReady!();
  const { warnings } = await generateText({
    model: anthropicProvider[kind]!(modelId),
    instructions: 'system',
    prompt: 'ping',
    maxOutputTokens: 32,
    maxRetries: 0,
    providerOptions: anthropicProvider.cacheControlForSystemPrompt() as never,
  });
  expect(fetchMock).toHaveBeenCalledTimes(1);
  const body = JSON.parse(String(fetchMock.mock.calls[0]![1]!.body)) as Record<string, unknown>;
  return { body, warnings };
}

describe('ai/providers/anthropic', () => {
  describe('thinking', () => {
    afterEach(() => {
      vi.unstubAllGlobals();
      vi.unstubAllEnvs();
    });

    it.each(['languageModel', 'visionModel'] as const)(
      'turns thinking off for claude-haiku-5-5 through %s',
      async kind => {
        const { body } = await sentRequest('claude-haiku-5-5', kind);
        expect(body).toMatchObject({
          model: 'claude-haiku-5-5',
          max_tokens: 32,
          thinking: { type: 'disabled' },
          // The caller's own provider options survive the merge.
          cache_control: { type: 'ephemeral' },
        });
      }
    );

    // The SDK drops or rewrites an unsupported `disabled` with a warning, so
    // no warning means the option was never passed.
    it.each(['claude-opus-5-5', 'claude-sonnet-5-5', 'claude-fable-5-2'])(
      'does not pass the option to %s, which cannot disable thinking',
      async modelId => {
        const { body, warnings } = await sentRequest(modelId, 'languageModel');
        expect(body).not.toHaveProperty('thinking');
        expect(warnings ?? []).toEqual([]);
      }
    );
  });

  describe('pricing.calculateCostUsd', () => {
    it('computes Sonnet 4.6 cost from input + output tokens', () => {
      // 1000 input → 1000/1e6 * $3 = $0.003
      // 500 output → 500/1e6 * $15 = $0.0075
      // Total = $0.0105
      const cost = anthropicProvider.pricing.calculateCostUsd('claude-sonnet-4-6', {
        inputTokens: 1000,
        outputTokens: 500,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
      });
      expect(cost).toBeCloseTo(0.0105, 6);
    });

    it('separates Sonnet cache-read and cache-write at the published prices', () => {
      // 1M cache-read tokens → $0.30
      // 1M cache-write tokens → $3.75
      const cost = anthropicProvider.pricing.calculateCostUsd('claude-sonnet-4-6', {
        inputTokens: 0,
        outputTokens: 0,
        cacheReadTokens: 1_000_000,
        cacheWriteTokens: 1_000_000,
      });
      expect(cost).toBeCloseTo(0.3 + 3.75, 6);
    });

    it('computes Haiku 5.5 cost in both short (<=100k) and long (>100k) prompt tiers', () => {
      // Short tier (prompt <= 100k): $0.10/1M input, $0.50/1M output, $0.01 cacheRead, $0.125 cacheWrite
      const shortCost = anthropicProvider.pricing.calculateCostUsd('claude-haiku-5-5', {
        inputTokens: 50_000,
        outputTokens: 10_000,
        cacheReadTokens: 20_000,
        cacheWriteTokens: 10_000,
      });
      expect(shortCost).toBeCloseTo(
        (50_000 / 1_000_000) * 0.1 +
          (10_000 / 1_000_000) * 0.5 +
          (20_000 / 1_000_000) * 0.01 +
          (10_000 / 1_000_000) * 0.125,
        8
      );

      // Long tier (prompt > 100k): $0.50/1M input, $2.50/1M output, $0.05 cacheRead, $0.625 cacheWrite
      const longCost = anthropicProvider.pricing.calculateCostUsd('claude-haiku-5-5', {
        inputTokens: 120_000,
        outputTokens: 10_000,
        cacheReadTokens: 20_000,
        cacheWriteTokens: 10_000,
      });
      expect(longCost).toBeCloseTo(
        (120_000 / 1_000_000) * 0.5 +
          (10_000 / 1_000_000) * 2.5 +
          (20_000 / 1_000_000) * 0.05 +
          (10_000 / 1_000_000) * 0.625,
        8
      );

      // Exact 100,000 boundary (including cache tokens) stays short tier; 100,001 flips to long tier.
      const atBoundary = anthropicProvider.pricing.calculateCostUsd('claude-haiku-5-5', {
        inputTokens: 60_000,
        outputTokens: 0,
        cacheReadTokens: 30_000,
        cacheWriteTokens: 10_000,
      });
      expect(atBoundary).toBeCloseTo(
        (60_000 / 1_000_000) * 0.1 + (30_000 / 1_000_000) * 0.01 + (10_000 / 1_000_000) * 0.125,
        8
      );

      const overBoundary = anthropicProvider.pricing.calculateCostUsd('claude-haiku-5-5', {
        inputTokens: 60_001,
        outputTokens: 0,
        cacheReadTokens: 30_000,
        cacheWriteTokens: 10_000,
      });
      expect(overBoundary).toBeCloseTo(
        (60_001 / 1_000_000) * 0.5 + (30_000 / 1_000_000) * 0.05 + (10_000 / 1_000_000) * 0.625,
        8
      );
    });

    it('ignores prototype keys in the pricing lookup', () => {
      const protoCost = anthropicProvider.pricing.calculateCostUsd('toString', {
        inputTokens: 1_000_000,
        outputTokens: 0,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
      });
      expect(protoCost).toBeGreaterThan(0);
    });

    it('computes Haiku 4.5 cost from input + output tokens', () => {
      const cost = anthropicProvider.pricing.calculateCostUsd('claude-haiku-4-5', {
        inputTokens: 1000,
        outputTokens: 500,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
      });
      expect(cost).toBeCloseTo(0.0035, 6);
    });

    it('computes the 5.x rows at their published input, output and cache rates', () => {
      const oneMillionEach = {
        inputTokens: 1_000_000,
        outputTokens: 1_000_000,
        cacheReadTokens: 1_000_000,
        cacheWriteTokens: 1_000_000,
      };
      for (const [modelId, expected] of [
        ['claude-sonnet-5-5', 2 + 10 + 0.1 + 2.5],
        ['claude-sonnet-5', 2 + 10 + 0.2 + 2.5],
        ['claude-opus-5-5', 4 + 20 + 0.2 + 5],
        ['claude-fable-5-2', 8 + 40 + 0.2 + 10],
        ['claude-fable-5-1', 10 + 50 + 0.25 + 12.5],
        ['claude-fable-5', 10 + 50 + 1 + 12.5],
      ] as const) {
        expect(
          anthropicProvider.pricing.calculateCostUsd(modelId, oneMillionEach),
          modelId
        ).toBeCloseTo(expected, 6);
      }
    });

    it('bills an unknown model id at the highest known tier instead of cheap Haiku', () => {
      const cost = anthropicProvider.pricing.calculateCostUsd('claude-future-9000', {
        inputTokens: 1_000_000,
        outputTokens: 1_000_000,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
      });
      expect(cost).toBeCloseTo(10 + 50, 6);
    });

    it('uses updated $5/$25 Opus pricing for Opus 4.5 through 4.8 and Opus 5', () => {
      for (const modelId of [
        'claude-opus-4-5',
        'claude-opus-4-5-20251101',
        'claude-opus-4-6',
        'claude-opus-4-7',
        'claude-opus-4-8',
        'claude-opus-5',
      ]) {
        const cost = anthropicProvider.pricing.calculateCostUsd(modelId, {
          inputTokens: 1_000_000,
          outputTokens: 1_000_000,
          cacheReadTokens: 0,
          cacheWriteTokens: 0,
        });
        expect(cost, modelId).toBeCloseTo(5 + 25, 6);
      }
    });

    it('excludes retired models from supportedModelIds and marks Opus 4.5 as retiring', () => {
      expect(anthropicProvider.supportedModelIds).not.toContain('claude-sonnet-4-5');
      expect(anthropicProvider.supportedModelIds).not.toContain('claude-sonnet-4-5-20250929');
      expect(anthropicProvider.supportedModelIds).not.toContain('claude-opus-4-1');
      expect(anthropicProvider.supportedModelIds).not.toContain('claude-opus-4-1-20250805');
      expect(anthropicProvider.retiringModels?.['claude-opus-4-5']).toBe('2027-01-22');
      expect(anthropicProvider.retiringModels?.['claude-opus-4-5-20251101']).toBe('2027-01-22');
    });
  });

  describe('cacheControlForSystemPrompt', () => {
    it('returns the Anthropic ephemeral cache marker', () => {
      expect(anthropicProvider.cacheControlForSystemPrompt()).toEqual({
        anthropic: { cacheControl: { type: 'ephemeral' } },
      });
    });
  });

  describe('isConfigured', () => {
    it('reads ANTHROPIC_API_KEY from process.env', () => {
      const original = process.env.ANTHROPIC_API_KEY;
      try {
        process.env.ANTHROPIC_API_KEY = '';
        expect(anthropicProvider.isConfigured()).toBe(false);
        process.env.ANTHROPIC_API_KEY = '   ';
        expect(anthropicProvider.isConfigured()).toBe(false);
        process.env.ANTHROPIC_API_KEY = 'sk-ant-test';
        expect(anthropicProvider.isConfigured()).toBe(true);
      } finally {
        if (original === undefined) {
          delete process.env.ANTHROPIC_API_KEY;
        } else {
          process.env.ANTHROPIC_API_KEY = original;
        }
      }
    });
  });

  describe('defaultModelId', () => {
    it('is claude-haiku-5-5', () => {
      expect(anthropicProvider.defaultModelId).toBe('claude-haiku-5-5');
    });
  });
});
