/**
 * slice 1 — Ollama provider activation tests.
 *
 * The provider routes through the community `ollama-ai-provider-v2`
 * package, which constructs a Vercel AI SDK language-model factory.
 * Network round-trips are deliberately not exercised here — the
 * factory only fires real HTTP traffic when the caller invokes
 * `generateText` / `generateObject`, which is the integration surface
 * of `completeAI` / `extractInvoiceFromImage` / `matchInvoiceLinesToProducts`.
 *
 * What this test pins:
 * - `id`, `defaultModelId`, free pricing for any usage shape.
 * - `isConfigured()` is unconditionally `true` (no API key surface;
 * the daemon either answers on the configured base URL or it
 * doesn't, and the first real call surfaces that).
 * - The base-URL resolver honours `OLLAMA_BASE_URL` and falls back to
 * `http://localhost:11434` when the env var is unset or blank.
 * - `languageModel` and `visionModel` exist and return non-null
 * builders (so the existing vision-capability check in
 * `extractInvoiceFromImage` passes).
 * - `cacheControlForSystemPrompt()` returns `undefined`.
 * - `embeddingModel` returns the Ollama embedding factory and
 * advertises `embeddinggemma` as the benchmark-selected provider default.
 */
import { TRPCError } from '@trpc/server';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ServerErrorWithCode } from '../../../lib/errorCodes.js';
import { createGuardedOllamaFetch } from './ollama-locality.js';
import { __ollamaInternals, ollamaProvider } from './ollama.js';

describe('ai/providers/ollama ( slice 1)', () => {
  describe('identity + pricing', () => {
    it('id is ollama', () => {
      expect(ollamaProvider.id).toBe('ollama');
    });

    it('defaultModelId is llama3.2', () => {
      expect(ollamaProvider.defaultModelId).toBe('llama3.2');
    });

    it('returns zero cost for any token usage shape', () => {
      const cost = ollamaProvider.pricing.calculateCostUsd('llama3.2', {
        inputTokens: 1_000_000,
        outputTokens: 1_000_000,
        cacheReadTokens: 1_000_000,
        cacheWriteTokens: 1_000_000,
      });
      expect(cost).toBe(0);
    });

    it('returns zero cost for an unknown model id', () => {
      const cost = ollamaProvider.pricing.calculateCostUsd('does-not-exist', {
        inputTokens: 999,
        outputTokens: 999,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
      });
      expect(cost).toBe(0);
    });
  });

  describe('isConfigured', () => {
    it('returns true regardless of OLLAMA_BASE_URL env var presence', () => {
      const original = process.env.OLLAMA_BASE_URL;
      try {
        delete process.env.OLLAMA_BASE_URL;
        expect(ollamaProvider.isConfigured()).toBe(true);
        process.env.OLLAMA_BASE_URL = 'https://gpu.lan:11434';
        expect(ollamaProvider.isConfigured()).toBe(true);
        process.env.OLLAMA_BASE_URL = '';
        expect(ollamaProvider.isConfigured()).toBe(true);
      } finally {
        if (original === undefined) {
          delete process.env.OLLAMA_BASE_URL;
        } else {
          process.env.OLLAMA_BASE_URL = original;
        }
      }
    });
  });

  describe('resolveBaseUrl (test internals)', () => {
    it('returns http://localhost:11434 by default', () => {
      const original = process.env.OLLAMA_BASE_URL;
      try {
        delete process.env.OLLAMA_BASE_URL;
        expect(__ollamaInternals.resolveBaseUrl()).toBe('http://localhost:11434');
        expect(__ollamaInternals.DEFAULT_OLLAMA_BASE_URL).toBe('http://localhost:11434');
      } finally {
        if (original === undefined) {
          delete process.env.OLLAMA_BASE_URL;
        } else {
          process.env.OLLAMA_BASE_URL = original;
        }
      }
    });

    it('honours OLLAMA_BASE_URL when set to a non-empty string', () => {
      const original = process.env.OLLAMA_BASE_URL;
      try {
        process.env.OLLAMA_BASE_URL = 'https://gpu.lan:11434';
        expect(__ollamaInternals.resolveBaseUrl()).toBe('https://gpu.lan:11434');
      } finally {
        if (original === undefined) {
          delete process.env.OLLAMA_BASE_URL;
        } else {
          process.env.OLLAMA_BASE_URL = original;
        }
      }
    });

    it('treats whitespace-only OLLAMA_BASE_URL as unset', () => {
      const original = process.env.OLLAMA_BASE_URL;
      try {
        process.env.OLLAMA_BASE_URL = '   ';
        expect(__ollamaInternals.resolveBaseUrl()).toBe('http://localhost:11434');
      } finally {
        if (original === undefined) {
          delete process.env.OLLAMA_BASE_URL;
        } else {
          process.env.OLLAMA_BASE_URL = original;
        }
      }
    });
  });

  describe('language + vision model factories', () => {
    it('languageModel returns a non-null model builder', async () => {
      await ollamaProvider.ensureReady?.();
      const model = ollamaProvider.languageModel('llama3.2');
      expect(model).toBeDefined();
      expect(model).not.toBeNull();
    });

    it('visionModel is defined as a function (capability hint)', () => {
      // `extractInvoiceFromImage` short-circuits when
      // `typeof provider.visionModel !== 'function'`; this assertion
      // pins the capability so a future regression cannot accidentally
      // drop the method.
      expect(typeof ollamaProvider.visionModel).toBe('function');
    });

    it('visionModel returns a non-null model builder', async () => {
      await ollamaProvider.ensureReady?.();
      const model = ollamaProvider.visionModel?.('llava');
      expect(model).toBeDefined();
      expect(model).not.toBeNull();
    });
  });

  describe('cacheControlForSystemPrompt', () => {
    it('returns undefined (Ollama exposes no provider-side cache control today)', () => {
      expect(ollamaProvider.cacheControlForSystemPrompt()).toBeUndefined();
    });
  });

  describe('embeddingModel', () => {
    // slice 2 — Ollama embeddings activated via
    // `ollama-ai-provider-v2.embedding(modelId)`. The factory itself
    // doesn't hit the network until `embedMany({ model, ... })` runs,
    // so the unit assertion is limited to the contract shape.
    it('is implemented and returns a model factory ( slice 2)', async () => {
      await ollamaProvider.ensureReady?.();
      expect(ollamaProvider.embeddingModel).toBeDefined();
      expect(typeof ollamaProvider.embeddingModel).toBe('function');
      const model = ollamaProvider.embeddingModel?.('embeddinggemma');
      expect(model).toBeDefined();
      expect(model).not.toBeNull();
    });

    it('advertises embeddinggemma as the canonical embedding model id', () => {
      // Cross-check against the test-internals constant so a future
      // change to `FALLBACK_EMBEDDING_MODEL_ID` (e.g. switching the
      // default) flips this assertion in one
      // place instead of letting the hard-coded literal silently
      // diverge from the provider object.
      expect(ollamaProvider.defaultEmbeddingModelId).toBe(
        __ollamaInternals.FALLBACK_EMBEDDING_MODEL_ID
      );
      expect(__ollamaInternals.FALLBACK_EMBEDDING_MODEL_ID).toBe('embeddinggemma');
    });
  });

  describe('rechazo de modelos cloud y verificación de localidad en /api/tags', () => {
    const originalBaseUrl = process.env.OLLAMA_BASE_URL;

    afterEach(() => {
      vi.unstubAllGlobals();
      __ollamaInternals.clearOllamaTagsCache();
      if (originalBaseUrl === undefined) {
        delete process.env.OLLAMA_BASE_URL;
      } else {
        process.env.OLLAMA_BASE_URL = originalBaseUrl;
      }
    });

    function expectCloudRefused(error: unknown, expectedModel: string): void {
      const candidate =
        error instanceof TRPCError
          ? error
          : error instanceof Error && error.cause instanceof TRPCError
            ? error.cause
            : null;
      expect(candidate).toBeInstanceOf(TRPCError);
      const cause = candidate!.cause;
      expect(cause).toBeInstanceOf(ServerErrorWithCode);
      expect((cause as ServerErrorWithCode).errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
      expect((cause as ServerErrorWithCode).details).toEqual({ model: expectedModel });
    }

    function tagsJsonResponse(models: unknown[]): Response {
      return new Response(JSON.stringify({ models }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    }

    it('rechaza sincrónicamente etiquetas cloud en languageModel, visionModel y embeddingModel', async () => {
      await ollamaProvider.ensureReady?.();
      const cloudModels = [
        'gpt-oss:120b-cloud',
        'qwen3:cloud',
        'qwen3:cloud:local',
        ' Qwen3-Coder:480B-Cloud ',
      ];
      for (const modelId of cloudModels) {
        for (const factory of [
          () => ollamaProvider.languageModel(modelId),
          () => ollamaProvider.visionModel?.(modelId),
          () => ollamaProvider.embeddingModel?.(modelId),
        ]) {
          let caught: unknown;
          try {
            factory();
          } catch (error) {
            caught = error;
          }
          expectCloudRefused(caught, modelId);
        }
      }
    });

    it('rechaza OLLAMA_BASE_URL apuntando a ollama.com o ollama.ai con o sin punto final', async () => {
      await ollamaProvider.ensureReady?.();
      for (const baseUrl of [
        'https://ollama.com',
        'https://api.ollama.com.',
        'https://ollama.ai',
        'https://registry.ollama.ai',
      ]) {
        process.env.OLLAMA_BASE_URL = baseUrl;
        for (const factory of [
          () => ollamaProvider.languageModel('llama3.2'),
          () => ollamaProvider.visionModel?.('llava'),
          () => ollamaProvider.embeddingModel?.('embeddinggemma'),
        ]) {
          let caught: unknown;
          try {
            factory();
          } catch (error) {
            caught = error;
          }
          expect(caught).toBeInstanceOf(TRPCError);
          expect(((caught as TRPCError).cause as ServerErrorWithCode).errorCode).toBe(
            'AI_OLLAMA_CLOUD_MODEL_REFUSED'
          );
        }
      }
    });

    it('rechaza esquemas no HTTP(S), credenciales, query, fragmentos y URLs inválidas con fallo cerrado', async () => {
      await ollamaProvider.ensureReady?.();
      for (const badUrl of [
        'file:///etc/passwd',
        'ftp://localhost:11434',
        'not-a-url',
        'http://localhost:11434?x=1',
        'http://localhost:11434?',
        'http://localhost:11434#frag',
        'http://user:pass@localhost:11434',
        'http://user@localhost:11434',
        'http://:pass@localhost:11434',
      ]) {
        process.env.OLLAMA_BASE_URL = badUrl;
        expect(() => ollamaProvider.languageModel('llama3.2'), badUrl).toThrow(Error);
        await expect(ollamaProvider.verifyModel?.('llama3.2'), badUrl).rejects.toThrow(Error);
      }
    });

    it('rechaza alias locales renombrados que exponen remote_host o remote_model en /api/tags sin enviar POST', async () => {
      await ollamaProvider.ensureReady?.();
      const postCalls: string[] = [];
      const fetchMock = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
        const url =
          typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        if (url.endsWith('/api/tags')) {
          return tagsJsonResponse([
            {
              name: 'mi-modelo:latest',
              model: 'mi-modelo:latest',
              remote_host: 'https://ollama.com:443',
              remote_model: 'gpt-oss:120b',
            },
            {
              name: 'solo-remote-model:latest',
              remote_model: 'qwen3:32b',
            },
          ]);
        }
        postCalls.push(`${init?.method ?? 'GET'} ${url}`);
        return new Response('{}', { status: 200 });
      });
      vi.stubGlobal('fetch', fetchMock);

      for (const alias of [
        'mi-modelo',
        'mi-modelo:latest',
        'mi-modelo:local',
        'library/mi-modelo',
        'Mi-Modelo',
        'solo-remote-model',
      ]) {
        __ollamaInternals.clearOllamaTagsCache();
        let caught: unknown;
        try {
          await ollamaProvider.verifyModel?.(alias);
        } catch (error) {
          caught = error;
        }
        expectCloudRefused(caught, alias);
      }

      // Incluso invocando doGenerate y doEmbed directamente en el SDK, el fetch protegido bloquea antes del POST.
      __ollamaInternals.clearOllamaTagsCache();
      let chatError: unknown;
      try {
        const lm = ollamaProvider.languageModel('mi-modelo');
        await lm.doGenerate({
          prompt: [{ role: 'user', content: [{ type: 'text', text: 'venta confidencial' }] }],
        });
      } catch (error) {
        chatError = error;
      }
      expectCloudRefused(chatError, 'mi-modelo');

      __ollamaInternals.clearOllamaTagsCache();
      let embedError: unknown;
      try {
        const em = ollamaProvider.embeddingModel!('mi-modelo');
        await em.doEmbed({ values: ['producto confidencial'] });
      } catch (error) {
        embedError = error;
      }
      expectCloudRefused(embedError, 'mi-modelo');

      expect(postCalls).toEqual([]);
    });

    it('falla cerrado ante modelos ausentes, respuestas 500, redirecciones, JSON inválido, payloads grandes y errores de red', async () => {
      const cases: Array<{ label: string; error: RegExp; impl: () => Promise<Response> }> = [
        {
          label: 'modelo ausente en /api/tags',
          error: /not installed/,
          impl: async () => tagsJsonResponse([{ name: 'otro-modelo:latest' }]),
        },
        {
          label: 'estado HTTP 500',
          error: /non-200/,
          impl: async () => new Response('internal error', { status: 500 }),
        },
        {
          label: 'redirección rechazada por redirect:error',
          error: /request failed/,
          impl: async () => {
            throw new TypeError('Failed to fetch: redirect not allowed');
          },
        },
        {
          label: 'JSON inválido',
          error: /invalid JSON/,
          impl: async () =>
            new Response('{not-json', {
              status: 200,
              headers: { 'content-type': 'application/json' },
            }),
        },
        {
          label: 'payload sin arreglo models',
          error: /invalid payload/,
          impl: async () =>
            new Response(JSON.stringify({ ok: true }), {
              status: 200,
              headers: { 'content-type': 'application/json' },
            }),
        },
        {
          label: 'stream chunked superior a 5 MB sin Content-Length',
          error: /size limit/,
          impl: async () => {
            const chunk = new Uint8Array(1024 * 1024);
            let sent = 0;
            const stream = new ReadableStream<Uint8Array>({
              pull(controller) {
                if (sent < 6) {
                  sent += 1;
                  controller.enqueue(chunk);
                } else {
                  controller.close();
                }
              },
            });
            return new Response(stream, { status: 200 });
          },
        },
        {
          label: 'error de conexión',
          error: /request failed/,
          impl: async () => {
            throw Object.assign(new Error('connect ECONNREFUSED'), { code: 'ECONNREFUSED' });
          },
        },
      ];

      for (const testCase of cases) {
        __ollamaInternals.clearOllamaTagsCache();
        const postCalls: string[] = [];
        const fetchMock = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
          const url =
            typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
          if (url.endsWith('/api/tags')) {
            expect(init?.redirect).toBe('error');
            return testCase.impl();
          }
          postCalls.push(url);
          return new Response('{}', { status: 200 });
        });

        let caught: unknown;
        try {
          await __ollamaInternals.verifyOllamaModelLocality('llama3.2', {
            baseUrl: 'http://localhost:11434',
            fetchFn: fetchMock,
          });
        } catch (error) {
          caught = error;
        }
        expect(caught, testCase.label).toBeInstanceOf(Error);
        expect((caught as Error).message, testCase.label).toMatch(testCase.error);
        expect(caught, testCase.label).not.toBeInstanceOf(TRPCError);
        expect(postCalls, testCase.label).toEqual([]);
      }
    });

    it('propaga redirect:error en las solicitudes POST delegadas a /api/chat y /api/embed', async () => {
      const seenRedirects: Array<{ url: string; redirect: RequestInit['redirect'] }> = [];
      const fetchMock = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
        const url =
          typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        seenRedirects.push({ url, redirect: init?.redirect });
        if (url.endsWith('/api/tags')) {
          return tagsJsonResponse([
            { name: 'llama3.2:latest', remote_host: '', remote_model: '' },
            { name: 'embeddinggemma:latest' },
          ]);
        }
        throw new TypeError('redirect blocked');
      });

      const guardedChat = createGuardedOllamaFetch('http://localhost:11434', 'llama3.2', fetchMock);
      await expect(
        guardedChat('http://localhost:11434/api/chat', { method: 'POST', body: '{}' })
      ).rejects.toThrow('redirect blocked');

      const guardedEmbed = createGuardedOllamaFetch(
        'http://localhost:11434',
        'embeddinggemma',
        fetchMock
      );
      await expect(
        guardedEmbed('http://localhost:11434/api/embed', { method: 'POST', body: '{}' })
      ).rejects.toThrow('redirect blocked');

      expect(seenRedirects).toContainEqual({
        url: 'http://localhost:11434/api/chat',
        redirect: 'error',
      });
      expect(seenRedirects).toContainEqual({
        url: 'http://localhost:11434/api/embed',
        redirect: 'error',
      });
    });

    it('permite modelos locales limpios y deduplica /api/tags por 5s sin cachear ausentes', async () => {
      let tagsCalls = 0;
      let currentModels: unknown[] = [
        { name: 'llama3.2:latest', remote_host: '', remote_model: '' },
        { name: 'embeddinggemma:latest' },
      ];
      const fetchMock = vi.fn(async () => {
        tagsCalls += 1;
        return tagsJsonResponse(currentModels);
      });

      await __ollamaInternals.verifyOllamaModelLocality('llama3.2', {
        baseUrl: 'http://localhost:11434',
        fetchFn: fetchMock,
        nowMs: 1_000,
      });
      // Dentro de la ventana de 5s se reutiliza la caché para variantes locales equivalentes y host normalizado.
      await __ollamaInternals.verifyOllamaModelLocality('library/llama3.2', {
        baseUrl: 'http://LOCALHOST:11434/',
        fetchFn: fetchMock,
        nowMs: 4_000,
      });
      await __ollamaInternals.verifyOllamaModelLocality('embeddinggemma', {
        baseUrl: 'http://localhost:11434',
        fetchFn: fetchMock,
        nowMs: 4_500,
      });
      expect(tagsCalls).toBe(1);

      // Un modelo ausente siempre fuerza una lectura fresca de /api/tags.
      await expect(
        __ollamaInternals.verifyOllamaModelLocality('recien-descargado', {
          baseUrl: 'http://localhost:11434',
          fetchFn: fetchMock,
          nowMs: 4_600,
        })
      ).rejects.toThrow(/not installed/);
      expect(tagsCalls).toBe(2);

      // Si el alias local es sobreescrito con un modelo remoto, al vencer el TTL de 5s se rechaza.
      currentModels = [
        {
          name: 'llama3.2:latest',
          remote_host: 'https://ollama.com:443',
          remote_model: 'gpt-oss:120b',
        },
      ];
      let caughtAfterTtl: unknown;
      try {
        await __ollamaInternals.verifyOllamaModelLocality('llama3.2', {
          baseUrl: 'http://localhost:11434',
          fetchFn: fetchMock,
          nowMs: 10_000,
        });
      } catch (error) {
        caughtAfterTtl = error;
      }
      expectCloudRefused(caughtAfterTtl, 'llama3.2');
      expect(tagsCalls).toBe(3);

      // clearOllamaTagsCache fuerza nueva verificación de inmediato.
      currentModels = [{ name: 'llama3.2:latest' }];
      __ollamaInternals.clearOllamaTagsCache();
      await __ollamaInternals.verifyOllamaModelLocality('llama3.2', {
        baseUrl: 'http://localhost:11434',
        fetchFn: fetchMock,
        nowMs: 10_100,
      });
      expect(tagsCalls).toBe(4);

      // La verificación de un servidor no aprueba el mismo modelo en otro.
      currentModels = [{ name: 'llama3.2:latest', remote_host: 'https://ollama.com:443' }];
      await expect(
        __ollamaInternals.verifyOllamaModelLocality('llama3.2', {
          baseUrl: 'http://gpu.lan:11434',
          fetchFn: fetchMock,
          nowMs: 10_200,
        })
      ).rejects.toThrow(/is refused/);
      expect(tagsCalls).toBe(5);
    });

    it('invalida la caché de /api/tags cuando el reloj del sistema retrocede', async () => {
      let tagsCalls = 0;
      const fetchMock = vi.fn(async () => {
        tagsCalls += 1;
        return tagsJsonResponse([{ name: 'llama3.2:latest' }]);
      });

      await __ollamaInternals.verifyOllamaModelLocality('llama3.2', {
        baseUrl: 'http://localhost:11434',
        fetchFn: fetchMock,
        nowMs: 100_000,
      });
      await __ollamaInternals.verifyOllamaModelLocality('llama3.2', {
        baseUrl: 'http://localhost:11434',
        fetchFn: fetchMock,
        nowMs: 50_000,
      });
      expect(tagsCalls).toBe(2);
    });

    const baseUrl = 'http://localhost:11434';
    const connectionRefused = () =>
      Object.assign(new TypeError('fetch failed'), {
        cause: Object.assign(new Error('connect ECONNREFUSED'), { code: 'ECONNREFUSED' }),
      });

    it('reintenta solo fallos transitorios de /api/tags cuando el llamador lo pide', async () => {
      const answers: Array<() => Response> = [
        () => {
          throw connectionRefused();
        },
        () => new Response('', { status: 503 }),
        () => tagsJsonResponse([{ name: 'llama3.2:latest' }]),
      ];
      const recovering = vi.fn(async () => answers[recovering.mock.calls.length - 1]!());
      await __ollamaInternals.verifyOllamaModelLocality('llama3.2', {
        baseUrl,
        fetchFn: recovering,
        retryDelaysMs: [0, 0],
      });
      expect(recovering).toHaveBeenCalledTimes(3);

      const definitive: Array<[string, RegExp, () => Response]> = [
        [
          'remoto',
          /is refused/,
          () => tagsJsonResponse([{ name: 'llama3.2', remote_host: 'https://ollama.com' }]),
        ],
        ['ausente', /not installed/, () => tagsJsonResponse([])],
        ['404', /non-200/, () => new Response('', { status: 404 })],
        ['JSON inválido', /invalid JSON/, () => new Response('{', { status: 200 })],
      ];
      for (const [label, error, answer] of definitive) {
        __ollamaInternals.clearOllamaTagsCache();
        const fetchMock = vi.fn(async () => answer());
        await expect(
          __ollamaInternals.verifyOllamaModelLocality('llama3.2', {
            baseUrl,
            fetchFn: fetchMock,
            retryDelaysMs: [0, 0],
          }),
          label
        ).rejects.toThrow(error);
        expect(fetchMock, label).toHaveBeenCalledTimes(1);
      }

      for (const [retryDelaysMs, attempts] of [
        [undefined, 1],
        [[0, 0], 3],
      ] as const) {
        const down = vi.fn(async () => {
          throw connectionRefused();
        });
        await expect(
          __ollamaInternals.verifyOllamaModelLocality('llama3.2', {
            baseUrl,
            fetchFn: down,
            retryDelaysMs,
          })
        ).rejects.toThrow(/request failed/);
        expect(down).toHaveBeenCalledTimes(attempts);
      }
    });

    it('un abort durante la espera entre reintentos corta de inmediato con la razón del llamador', async () => {
      const controller = new AbortController();
      const reason = new Error('cliente desconectado');
      const down = vi.fn(async () => {
        setTimeout(() => controller.abort(reason), 0);
        throw connectionRefused();
      });
      await expect(
        __ollamaInternals.verifyOllamaModelLocality('llama3.2', {
          baseUrl,
          fetchFn: down,
          signal: controller.signal,
          retryDelaysMs: [60_000],
        })
      ).rejects.toBe(reason);
      expect(down).toHaveBeenCalledTimes(1);
    });

    it('el fetch protegido entrega fallos transitorios como reintentables para el AI SDK', async () => {
      const post = { method: 'POST', body: '{}' };
      for (const [status, isRetryable] of [
        [503, true],
        [404, false],
      ] as const) {
        const fetchMock = vi.fn(async () => new Response('', { status }));
        await expect(
          createGuardedOllamaFetch(baseUrl, 'llama3.2', fetchMock)(`${baseUrl}/api/embed`, post)
        ).rejects.toMatchObject({ name: 'AI_APICallError', isRetryable, statusCode: status });
        expect(fetchMock).toHaveBeenCalledTimes(1);
      }
    });

    it('una respuesta vieja de /api/tags no pisa la más reciente ni rellena la caché limpiada', async () => {
      const local = () => tagsJsonResponse([{ name: 'llama3.2:latest' }]);
      const remote = () =>
        tagsJsonResponse([{ name: 'llama3.2:latest', remote_host: 'https://ollama.com:443' }]);
      const verify = (fetchFn: () => Promise<Response>) =>
        __ollamaInternals.verifyOllamaModelLocality('llama3.2', { baseUrl, fetchFn });
      const deferred = () => {
        let resolve!: (response: Response) => void;
        const promise = new Promise<Response>(done => {
          resolve = done;
        });
        return { promise, resolve };
      };

      const slow = deferred();
      const older = verify(() => slow.promise);
      await expect(verify(async () => remote())).rejects.toThrow(/is refused/);
      slow.resolve(local());
      await older;
      await expect(verify(async () => remote())).rejects.toThrow(/is refused/);

      __ollamaInternals.clearOllamaTagsCache();
      const inFlight = deferred();
      const beforeClear = verify(() => inFlight.promise);
      __ollamaInternals.clearOllamaTagsCache();
      inFlight.resolve(local());
      await beforeClear;
      await expect(verify(async () => remote())).rejects.toThrow(/is refused/);
    });

    it('impide parser differentials en /api/tags y permite modelos locales legítimos', async () => {
      await ollamaProvider.ensureReady?.();
      const postCalls: string[] = [];
      const fetchMock = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
        const url =
          typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        if (url.endsWith('/api/tags')) {
          return tagsJsonResponse([
            { name: 'llama3.2:latest', model: 'llama3.2:latest' },
            { name: 'qwen2.5:7b-instruct', model: 'qwen2.5:7b-instruct' },
            { name: 'user/model:tag', model: 'user/model:tag' },
          ]);
        }
        postCalls.push(`${init?.method ?? 'GET'} ${url}`);
        return new Response('{}', { status: 200 });
      });
      vi.stubGlobal('fetch', fetchMock);

      for (const validLocal of [
        'llama3.2',
        'llama3.2:latest',
        'qwen2.5:7b-instruct',
        'user/model:tag',
        'library/llama3.2',
        'registry.ollama.ai/library/llama3.2',
      ]) {
        await expect(ollamaProvider.verifyModel?.(validLocal), validLocal).resolves.toBeUndefined();
      }

      for (const cloudBypass of [
        'llama3.2:latest@-cloud',
        'llama3.2:latest@sha256:deadbeef-cloud',
        'ollama.com/library/llama3.2:latest',
      ]) {
        let verifyErr: unknown;
        try {
          await ollamaProvider.verifyModel?.(cloudBypass);
        } catch (error) {
          verifyErr = error;
        }
        expectCloudRefused(verifyErr, cloudBypass);
        expect(() => ollamaProvider.languageModel(cloudBypass), cloudBypass).toThrow(TRPCError);
        expect(() => ollamaProvider.embeddingModel!(cloudBypass), cloudBypass).toThrow(TRPCError);
      }

      // llama3.2:local no coincide con llama3.2:latest en /api/tags y falla cerrado antes de POST.
      await expect(ollamaProvider.verifyModel?.('llama3.2:local')).rejects.toThrow(/not installed/);
      await expect(
        ollamaProvider.languageModel('llama3.2:local').doGenerate({
          prompt: [{ role: 'user', content: [{ type: 'text', text: 'venta confidencial' }] }],
        })
      ).rejects.toThrow();
      await expect(
        ollamaProvider.embeddingModel!('llama3.2:local').doEmbed({
          values: ['producto confidencial'],
        })
      ).rejects.toThrow();

      expect(postCalls).toEqual([]);
    });
  });
});
