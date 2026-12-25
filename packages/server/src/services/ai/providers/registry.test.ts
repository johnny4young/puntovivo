import { describe, expect, it } from 'vitest';

import { anthropicProvider } from './anthropic.js';
import { DEFAULT_PROVIDER_ID, getProvider, isRetiredModel, listProviders } from './registry.js';
import type { AIProviderId } from './types.js';

describe('ai/providers/registry', () => {
  describe('DEFAULT_PROVIDER_ID', () => {
    it('is anthropic', () => {
      expect(DEFAULT_PROVIDER_ID).toBe('anthropic');
    });
  });

  describe('getProvider', () => {
    it('returns the anthropic instance when called without an argument', () => {
      const provider = getProvider();
      expect(provider).toBe(anthropicProvider);
    });

    it('returns the anthropic instance when called with null', () => {
      const provider = getProvider(null);
      expect(provider).toBe(anthropicProvider);
    });

    it('returns the anthropic instance when explicitly asked for it', () => {
      const provider = getProvider('anthropic');
      expect(provider).toBe(anthropicProvider);
    });

    it('returns the OpenAI provider', () => {
      const provider = getProvider('openai');
      expect(provider.id).toBe('openai');
    });

    //  slice 1 — Ollama provider activated. The
    // `isNotImplemented` flag flips to `false`; the registry can no
    // longer represent a stub provider here. A future stub (e.g. a
    // brand-new provider id) would land its own assertion when that
    // happens.
    it('returns the Ollama provider', () => {
      const provider = getProvider('ollama');
      expect(provider.id).toBe('ollama');
    });
  });

  describe('listProviders', () => {
    it('returns one entry per registered provider', () => {
      const list = listProviders();
      expect(list).toHaveLength(3);
      expect(list.map(entry => entry.id)).toEqual(['anthropic', 'openai', 'ollama']);
    });

    it('returns each provider default model', () => {
      const list = listProviders();
      const byId = Object.fromEntries(list.map(entry => [entry.id, entry] as const));
      expect(byId.anthropic.defaultModelId).toBeTruthy();
      expect(byId.openai.defaultModelId).toBeTruthy();
      expect(byId.ollama.defaultModelId).toBeTruthy();
    });

    it('solo avisa del retiro de modelos que todavía se pueden elegir', () => {
      const openaiEntry = (now: Date) => listProviders(now).find(entry => entry.id === 'openai')!;
      const before = openaiEntry(new Date('2027-01-13T23:59:59.999Z'));
      expect(before.retiringModels).toHaveProperty(['gpt-4.1'], '2027-01-14');
      // Retiring at OpenAI, but this app never offered it.
      expect(before.retiringModels).not.toHaveProperty(['gpt-4o-2024-11-20']);

      const after = openaiEntry(new Date('2027-01-14T00:00:00.000Z'));
      expect(after.supportedModelIds).toEqual(['gpt-6-luna']);
      expect(after).not.toHaveProperty('retiringModels');
    });
  });

  describe('retiro de modelos', () => {
    it('reconoce los modelos de OpenAI ya retirados', () => {
      const now = new Date('2026-12-24T00:00:00.000Z');
      expect(isRetiredModel(getProvider('openai'), 'gpt-4-turbo', now)).toBe(true);
    });

    it.each<AIProviderId>(['anthropic', 'openai', 'ollama'])(
      'no usa por defecto en %s un modelo retirado ni con retiro anunciado',
      id => {
        const provider = getProvider(id);
        const leaving = [
          ...Object.keys(provider.retiringModels ?? {}),
          ...(provider.retiredModelIds ?? []),
        ];
        expect(leaving).not.toContain(provider.defaultModelId);
        expect(leaving).not.toContain(provider.defaultEmbeddingModelId);
        if (provider.supportedModelIds) {
          expect(provider.supportedModelIds).toContain(provider.defaultModelId);
        }
      }
    );
  });
});
