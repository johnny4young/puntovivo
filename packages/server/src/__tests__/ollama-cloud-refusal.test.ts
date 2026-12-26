/**
 * Pruebas integrales de rechazo de modelos Ollama en la nube en configuración
 * y en los 7 puntos de ejecución que admiten Ollama, más regresión de transcripción.
 */
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { TRPCError } from '@trpc/server';
import { eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  aiAuditLog,
  aiBudgetReservations,
  companies,
  sites,
  tenants,
  users,
} from '../db/schema.js';
import { ServerErrorWithCode, type ServerErrorCode } from '../lib/errorCodes.js';
import { completeAI, resolveAISettings, writeAISettings } from '../services/ai/client.js';
import { runCopilotChat } from '../services/ai/copilot/chat.js';
import * as copilotSnapshot from '../services/ai/copilot/snapshot.js';
import { embedText, embedTexts, suggestProductCategory } from '../services/ai/embeddings.js';
import * as providerError from '../services/ai/provider-error.js';
import { __ollamaInternals } from '../services/ai/providers/ollama.js';
import { extractInvoiceFromImage } from '../services/ai/vision/invoice-ocr.js';
import { parseVoiceCartCommand } from '../services/ai/voice/parse-cart-command/parse.js';
import { transcribeAudio } from '../services/ai/voice/transcribe.js';
import { aiTiebreak } from '../services/payments/ai-tiebreak.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { withProviderFailureLog } from './utils/ai-error-privacy.js';

let server: PuntovivoServer;

const ONE_PIXEL_PNG_BASE64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=';

async function expectServerError(
  promise: Promise<unknown>,
  expectedCode: ServerErrorCode
): Promise<TRPCError> {
  let caught: unknown;
  try {
    await promise;
  } catch (error) {
    caught = error;
  }
  expect(caught).toBeInstanceOf(TRPCError);
  const cause = (caught as TRPCError).cause;
  expect(cause).toBeInstanceOf(ServerErrorWithCode);
  expect((cause as ServerErrorWithCode).errorCode).toBe(expectedCode);
  return caught as TRPCError;
}

function seedOllamaTenant(options: {
  enabled?: boolean;
  monthlyBudgetUsd?: number;
  providerId?: 'ollama' | 'openai' | 'anthropic';
  modelId?: string | null;
}) {
  const db = getDatabase();
  const tenantId = `ollama-guard-${nanoid(8)}`;
  const companyId = `company-${nanoid(8)}`;
  const siteId = `site-${nanoid(8)}`;
  const userId = `user-${nanoid(8)}`;
  const nowIso = new Date().toISOString();

  db.insert(tenants)
    .values({
      id: tenantId,
      name: 'Negocio Ollama Prueba',
      slug: tenantId,
      settings: {
        ai: {
          enabled: options.enabled ?? true,
          monthlyBudgetUsd: options.monthlyBudgetUsd ?? 25,
          providerId: options.providerId ?? 'ollama',
          modelId: options.modelId ?? null,
          features: {
            copilot: { enabled: true },
            invoiceOcr: { enabled: true },
            embeddings: { enabled: true },
          },
        },
      },
      createdAt: nowIso,
      updatedAt: nowIso,
    })
    .run();

  db.insert(companies)
    .values({
      id: companyId,
      tenantId,
      name: 'Empresa Ollama Prueba',
      createdAt: nowIso,
      updatedAt: nowIso,
    })
    .run();

  db.insert(sites)
    .values({
      id: siteId,
      tenantId,
      companyId,
      name: 'Sede Principal',
      isActive: true,
      createdAt: nowIso,
      updatedAt: nowIso,
    })
    .run();

  db.insert(users)
    .values({
      id: userId,
      tenantId,
      email: `${userId}@local.test`,
      name: 'Admin Ollama',
      passwordHash: 'not-used-in-direct-caller',
      role: 'admin',
      isActive: true,
      createdAt: nowIso,
      updatedAt: nowIso,
    })
    .run();

  return { db, tenantId, siteId, userId };
}

function createAdminCaller(tenantId: string, userId: string, siteId: string) {
  const db = getDatabase();
  const ctx: Context = {
    req: {
      server: server.app,
      headers: {},
      user: { userId, email: `${userId}@local.test`, role: 'admin', tenantId },
      jwtVerify: async () => {},
    } as unknown as Context['req'],
    res: {} as Context['res'],
    db,
    user: { id: userId, email: `${userId}@local.test`, role: 'admin', tenantId },
    tenantId,
    siteId,
  };
  return appRouter.createCaller(ctx);
}

function stubTagsFetch(models: unknown[] | Error, postCalls: string[]): ReturnType<typeof vi.fn> {
  const fetchMock = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
    if (url.endsWith('/api/tags')) {
      if (models instanceof Error) {
        throw models;
      }
      return new Response(JSON.stringify({ models }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    }
    postCalls.push(`${init?.method ?? 'GET'} ${url}`);
    return new Response('{}', { status: 200 });
  });
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
});

afterAll(async () => {
  await server.close();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  __ollamaInternals.clearOllamaTagsCache();
});

describe('guarda de modelos cloud de Ollama en configuración y tRPC', () => {
  it('rechaza etiquetas cloud al guardar configuración nueva o editada y permite etiquetas locales', async () => {
    const { db, tenantId, siteId, userId } = seedOllamaTenant({
      enabled: true,
      providerId: 'ollama',
      modelId: 'llama3.2',
    });
    const caller = createAdminCaller(tenantId, userId, siteId);

    await expectServerError(
      writeAISettings(db, tenantId, { providerId: 'ollama', modelId: 'gpt-oss:120b-cloud' }),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );
    for (const bypassed of [
      'qwen3:cloud:local:local',
      'gpt-oss:120b-cloud:local:local',
      'qwen3:cloud/',
      'llama3.2:latest@-cloud',
      'ollama.com/library/llama3.2:latest',
    ]) {
      await expectServerError(
        writeAISettings(db, tenantId, { providerId: 'ollama', modelId: bypassed }),
        'AI_OLLAMA_CLOUD_MODEL_REFUSED'
      );
    }
    await expectServerError(
      caller.ai.settings.update({
        enabled: true,
        monthlyBudgetUsd: 25,
        providerId: 'ollama',
        modelId: 'qwen3:cloud',
      }),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );

    const savedRes = await caller.ai.settings.update({
      enabled: true,
      monthlyBudgetUsd: 25,
      providerId: 'ollama',
      modelId: 'qwen2.5:14b',
    });
    expect(savedRes).toEqual({ ok: true });
    const saved = await caller.ai.settings.get();
    expect(saved.modelId).toBe('qwen2.5:14b');
  });

  it('conserva visible un modelo cloud heredado, permite apagar IA o bajar presupuesto, pero impide reactivarlo', async () => {
    const { db, tenantId, siteId, userId } = seedOllamaTenant({
      enabled: true,
      monthlyBudgetUsd: 40,
      providerId: 'ollama',
      modelId: 'gpt-oss:120b-cloud',
    });
    const caller = createAdminCaller(tenantId, userId, siteId);

    const visible = await resolveAISettings(db, tenantId);
    expect(visible.modelId).toBe('gpt-oss:120b-cloud');
    expect(visible.modelMigratedFrom).toBeNull();

    // Payload completo tal como lo envía CompanyAISettingsCard al apagar IA.
    const disableRes = await caller.ai.settings.update({
      enabled: false,
      monthlyBudgetUsd: 10,
      providerId: 'ollama',
      modelId: 'gpt-oss:120b-cloud',
    });
    expect(disableRes).toEqual({ ok: true });
    const disabled = await caller.ai.settings.get();
    expect(disabled.enabled).toBe(false);
    expect(disabled.monthlyBudgetUsd).toBe(10);
    expect(disabled.modelId).toBe('gpt-oss:120b-cloud');

    // Reactivar IA manteniendo el modelo cloud heredado debe rechazarse.
    await expectServerError(
      caller.ai.settings.update({
        enabled: true,
        monthlyBudgetUsd: 10,
        providerId: 'ollama',
        modelId: 'gpt-oss:120b-cloud',
      }),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );

    // Cambiar el modelo heredado a otro modelo cloud aunque siga apagada también se rechaza.
    await expectServerError(
      caller.ai.settings.update({
        enabled: false,
        monthlyBudgetUsd: 10,
        providerId: 'ollama',
        modelId: 'qwen3:cloud',
      }),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );
  });
});

describe('rechazo previo al envío en los 7 puntos de ejecución con Ollama', () => {
  it('completeAI rechaza etiqueta cloud y alias remoto sin reservar presupuesto, propaga abort y registra fallos de /api/tags', async () => {
    const postCalls: string[] = [];
    stubTagsFetch(
      [{ name: 'alias-remoto:latest', remote_host: 'https://ollama.com:443' }],
      postCalls
    );

    const cloudTenant = seedOllamaTenant({ modelId: 'gpt-oss:120b-cloud' });
    await expectServerError(
      completeAI(
        {
          db: cloudTenant.db,
          tenantId: cloudTenant.tenantId,
          siteId: cloudTenant.siteId,
          userId: cloudTenant.userId,
        },
        { feature: 'completeTest', prompt: 'hola' }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );

    const aliasTenant = seedOllamaTenant({ modelId: 'alias-remoto' });
    await expectServerError(
      completeAI(
        {
          db: aliasTenant.db,
          tenantId: aliasTenant.tenantId,
          siteId: aliasTenant.siteId,
          userId: aliasTenant.userId,
        },
        { feature: 'completeTest', prompt: 'hola' }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );

    expect(
      aliasTenant.db
        .select()
        .from(aiBudgetReservations)
        .where(eq(aiBudgetReservations.tenantId, aliasTenant.tenantId))
        .all()
    ).toEqual([]);
    expect(postCalls).toEqual([]);

    // Abort del cliente durante /api/tags se propaga sin envolver en AI_PROVIDER_ERROR.
    const abortController = new AbortController();
    const abortReason = new Error('cliente desconectado');
    abortController.abort(abortReason);
    await expect(
      completeAI(
        {
          db: aliasTenant.db,
          tenantId: aliasTenant.tenantId,
          siteId: aliasTenant.siteId,
          userId: aliasTenant.userId,
          abortSignal: abortController.signal,
        },
        { feature: 'completeTest', prompt: 'hola' }
      )
    ).rejects.toBe(abortReason);

    // Fallo de /api/tags registra logProviderFailure y devuelve AI_PROVIDER_ERROR.
    __ollamaInternals.clearOllamaTagsCache();
    stubTagsFetch(new Error('ECONNREFUSED'), postCalls);
    await withProviderFailureLog(async () => {
      await expectServerError(
        completeAI(
          {
            db: aliasTenant.db,
            tenantId: aliasTenant.tenantId,
            siteId: aliasTenant.siteId,
            userId: aliasTenant.userId,
          },
          { feature: 'completeTest', prompt: 'hola' }
        ),
        'AI_PROVIDER_ERROR'
      );
    });
    expect(postCalls).toEqual([]);
  });

  it('runCopilotChat rechaza antes de materializar snapshot y registra logProviderFailure si /api/tags falla', async () => {
    const postCalls: string[] = [];
    const snapshotSpy = vi.spyOn(copilotSnapshot, 'createCopilotSnapshot');
    stubTagsFetch([{ name: 'alias-copilot:latest', remote_model: 'gpt-oss:120b' }], postCalls);

    const cloudTenant = seedOllamaTenant({ modelId: 'qwen3:cloud' });
    await expectServerError(
      runCopilotChat(
        {
          db: cloudTenant.db,
          tenantId: cloudTenant.tenantId,
          siteId: cloudTenant.siteId,
          userId: cloudTenant.userId,
        },
        { messages: [{ role: 'user', content: 'ventas de hoy' }] }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );

    const aliasTenant = seedOllamaTenant({ modelId: 'alias-copilot' });
    await expectServerError(
      runCopilotChat(
        {
          db: aliasTenant.db,
          tenantId: aliasTenant.tenantId,
          siteId: aliasTenant.siteId,
          userId: aliasTenant.userId,
        },
        { messages: [{ role: 'user', content: 'ventas de hoy' }] }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );

    expect(snapshotSpy).not.toHaveBeenCalled();
    const aliasAudit = aliasTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, aliasTenant.tenantId))
      .all();
    expect(aliasAudit).toHaveLength(1);
    expect(aliasAudit[0]?.errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
    expect(aliasAudit[0]?.costState).toBe('not_incurred');
    expect(
      aliasTenant.db
        .select()
        .from(aiBudgetReservations)
        .where(eq(aiBudgetReservations.tenantId, aliasTenant.tenantId))
        .all()
    ).toEqual([]);

    __ollamaInternals.clearOllamaTagsCache();
    stubTagsFetch(new Error('daemon caído'), postCalls);
    await withProviderFailureLog(async () => {
      await expectServerError(
        runCopilotChat(
          {
            db: aliasTenant.db,
            tenantId: aliasTenant.tenantId,
            siteId: aliasTenant.siteId,
            userId: aliasTenant.userId,
          },
          { messages: [{ role: 'user', content: 'ventas de hoy' }] }
        ),
        'AI_PROVIDER_ERROR'
      );
    });
    expect(snapshotSpy).not.toHaveBeenCalled();
    expect(postCalls).toEqual([]);
  });

  it('extractInvoiceFromImage rechaza nube y alias remoto, propaga abort y registra fallos de /api/tags', async () => {
    const postCalls: string[] = [];
    stubTagsFetch(
      [{ name: 'vision-remoto:latest', remote_host: 'https://ollama.com:443' }],
      postCalls
    );

    const cloudTenant = seedOllamaTenant({ modelId: 'qwen3-vl:cloud' });
    await expectServerError(
      extractInvoiceFromImage(
        {
          db: cloudTenant.db,
          tenantId: cloudTenant.tenantId,
          siteId: cloudTenant.siteId,
          userId: cloudTenant.userId,
        },
        { imageBase64: ONE_PIXEL_PNG_BASE64, mimeType: 'image/png' }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );

    const aliasTenant = seedOllamaTenant({ modelId: 'vision-remoto' });
    await expectServerError(
      extractInvoiceFromImage(
        {
          db: aliasTenant.db,
          tenantId: aliasTenant.tenantId,
          siteId: aliasTenant.siteId,
          userId: aliasTenant.userId,
        },
        { imageBase64: ONE_PIXEL_PNG_BASE64, mimeType: 'image/png' }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );

    const abortController = new AbortController();
    const abortReason = new Error('upload cancelado');
    abortController.abort(abortReason);
    await expect(
      extractInvoiceFromImage(
        {
          db: aliasTenant.db,
          tenantId: aliasTenant.tenantId,
          siteId: aliasTenant.siteId,
          userId: aliasTenant.userId,
          abortSignal: abortController.signal,
        },
        { imageBase64: ONE_PIXEL_PNG_BASE64, mimeType: 'image/png' }
      )
    ).rejects.toBe(abortReason);

    __ollamaInternals.clearOllamaTagsCache();
    stubTagsFetch(new Error('timeout'), postCalls);
    await withProviderFailureLog(async () => {
      await expectServerError(
        extractInvoiceFromImage(
          {
            db: aliasTenant.db,
            tenantId: aliasTenant.tenantId,
            siteId: aliasTenant.siteId,
            userId: aliasTenant.userId,
          },
          { imageBase64: ONE_PIXEL_PNG_BASE64, mimeType: 'image/png' }
        ),
        'AI_PROVIDER_ERROR'
      );
    });
    expect(postCalls).toEqual([]);
  });

  it('embedText, embedTexts y suggestProductCategory bloquean modelos remotos y presupuesto 0 no llama /api/tags', async () => {
    const postCalls: string[] = [];
    const fetchMock = stubTagsFetch(
      [
        {
          name: 'embeddinggemma:latest',
          remote_host: 'https://ollama.com:443',
          remote_model: 'embeddinggemma',
        },
        {
          name: 'cat-remoto:latest',
          remote_host: 'https://ollama.com:443',
        },
      ],
      postCalls
    );

    // Presupuesto 0 debe cortar antes de consultar /api/tags.
    const zeroBudgetTenant = seedOllamaTenant({ monthlyBudgetUsd: 0 });
    const zeroRes = await embedText(
      {
        db: zeroBudgetTenant.db,
        tenantId: zeroBudgetTenant.tenantId,
        siteId: zeroBudgetTenant.siteId,
        userId: zeroBudgetTenant.userId,
        capability: 'semanticSearch',
      },
      'café molido'
    );
    expect(zeroRes).toBeNull();
    expect(fetchMock).not.toHaveBeenCalled();
    const zeroAudit = zeroBudgetTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, zeroBudgetTenant.tenantId))
      .all();
    expect(zeroAudit[0]?.errorCode).toBe('AI_BUDGET_EXCEEDED');
    expect(zeroAudit[0]?.costState).toBe('not_incurred');

    // Presupuesto positivo ya agotado también corta antes de /api/tags incluso con Ollama caído.
    const exhaustedTenant = seedOllamaTenant({ monthlyBudgetUsd: 10 });
    exhaustedTenant.db
      .insert(aiAuditLog)
      .values({
        id: `audit-${nanoid(8)}`,
        tenantId: exhaustedTenant.tenantId,
        siteId: exhaustedTenant.siteId,
        userId: exhaustedTenant.userId,
        feature: 'semanticSearch',
        providerId: 'openai',
        modelId: 'text-embedding-3-small',
        inputTokens: 100,
        outputTokens: 0,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
        costUsd: 10,
        costState: 'estimated',
        durationMs: 10,
        errorCode: null,
        createdAt: new Date().toISOString(),
      })
      .run();
    const offlineFetch = vi.fn(async () => {
      throw new Error('connect ECONNREFUSED');
    });
    vi.stubGlobal('fetch', offlineFetch);
    expect(
      await embedText(
        {
          db: exhaustedTenant.db,
          tenantId: exhaustedTenant.tenantId,
          siteId: exhaustedTenant.siteId,
          userId: exhaustedTenant.userId,
          capability: 'semanticSearch',
        },
        'café molido'
      )
    ).toBeNull();
    expect(
      await embedTexts(
        {
          db: exhaustedTenant.db,
          tenantId: exhaustedTenant.tenantId,
          siteId: exhaustedTenant.siteId,
          userId: exhaustedTenant.userId,
          capability: 'catalogEmbeddings',
        },
        ['café', 'azúcar']
      )
    ).toBeNull();
    expect(offlineFetch).not.toHaveBeenCalled();
    const exhaustedAudits = exhaustedTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, exhaustedTenant.tenantId))
      .all()
      .filter(row => row.errorCode !== null);
    expect(exhaustedAudits).toHaveLength(2);
    for (const row of exhaustedAudits) {
      expect(row.errorCode).toBe('AI_BUDGET_EXCEEDED');
      expect(row.costState).toBe('not_incurred');
    }

    vi.stubGlobal('fetch', fetchMock);

    // embeddinggemma marcado remoto en /api/tags retorna null y registra AI_OLLAMA_CLOUD_MODEL_REFUSED.
    const embedTenant = seedOllamaTenant({ monthlyBudgetUsd: 25 });
    expect(
      await embedText(
        {
          db: embedTenant.db,
          tenantId: embedTenant.tenantId,
          siteId: embedTenant.siteId,
          userId: embedTenant.userId,
          capability: 'semanticSearch',
        },
        'café molido'
      )
    ).toBeNull();
    expect(
      await embedTexts(
        {
          db: embedTenant.db,
          tenantId: embedTenant.tenantId,
          siteId: embedTenant.siteId,
          userId: embedTenant.userId,
          capability: 'catalogEmbeddings',
        },
        ['café', 'azúcar']
      )
    ).toBeNull();

    const embedAudits = embedTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, embedTenant.tenantId))
      .all();
    expect(embedAudits).toHaveLength(2);
    for (const row of embedAudits) {
      expect(row.errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
      expect(row.costState).toBe('not_incurred');
    }

    // suggestProductCategory rechaza tanto etiqueta :cloud como alias remoto.
    const cloudCatTenant = seedOllamaTenant({ modelId: 'qwen3:cloud' });
    expect(
      await suggestProductCategory(
        cloudCatTenant.db,
        cloudCatTenant.tenantId,
        { name: 'Pan tajado' },
        [{ id: 'cat-1', name: 'Panadería' }]
      )
    ).toBeNull();

    const aliasCatTenant = seedOllamaTenant({ modelId: 'cat-remoto' });
    expect(
      await suggestProductCategory(
        aliasCatTenant.db,
        aliasCatTenant.tenantId,
        { name: 'Pan tajado' },
        [{ id: 'cat-1', name: 'Panadería' }]
      )
    ).toBeNull();

    expect(postCalls).toEqual([]);
  });

  it('parseVoiceCartCommand registra costState not_incurred tanto en rechazo cloud como en modelo ausente', async () => {
    const postCalls: string[] = [];
    stubTagsFetch([{ name: 'voz-remoto:latest', remote_model: 'gpt-oss:120b' }], postCalls);

    const cloudTenant = seedOllamaTenant({ modelId: 'gpt-oss:120b-cloud' });
    await expectServerError(
      parseVoiceCartCommand(
        {
          db: cloudTenant.db,
          tenantId: cloudTenant.tenantId,
          siteId: cloudTenant.siteId,
          userId: cloudTenant.userId,
        },
        { transcript: 'agrega dos leches' }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );
    const cloudAudit = cloudTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, cloudTenant.tenantId))
      .all();
    expect(cloudAudit[0]?.errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
    expect(cloudAudit[0]?.costState).toBe('not_incurred');

    const aliasTenant = seedOllamaTenant({ modelId: 'voz-remoto' });
    await expectServerError(
      parseVoiceCartCommand(
        {
          db: aliasTenant.db,
          tenantId: aliasTenant.tenantId,
          siteId: aliasTenant.siteId,
          userId: aliasTenant.userId,
        },
        { transcript: 'agrega dos leches' }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );

    const absentTenant = seedOllamaTenant({ modelId: 'no-instalado' });
    await withProviderFailureLog(async () => {
      await expectServerError(
        parseVoiceCartCommand(
          {
            db: absentTenant.db,
            tenantId: absentTenant.tenantId,
            siteId: absentTenant.siteId,
            userId: absentTenant.userId,
          },
          { transcript: 'agrega dos leches' }
        ),
        'AI_PROVIDER_ERROR'
      );
    });
    const absentAudit = absentTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, absentTenant.tenantId))
      .all();
    expect(absentAudit[0]?.errorCode).toBe('AI_PROVIDER_ERROR');
    expect(absentAudit[0]?.costState).toBe('not_incurred');
    expect(postCalls).toEqual([]);
  });

  it('aiTiebreak degrada sin enviar datos y registra not_incurred con código específico en rechazo cloud o fallo de /api/tags', async () => {
    const postCalls: string[] = [];
    stubTagsFetch(
      [{ name: 'tie-remoto:latest', remote_host: 'https://ollama.com:443' }],
      postCalls
    );

    const sampleInput = {
      statementReference: 'REF-100',
      statementAmount: 50000,
      statementCurrency: 'COP',
      statementCreatedAt: '2026-12-20T10:00:00.000Z',
      candidates: [
        {
          salePaymentId: 'sp-1',
          reference: 'REF-100',
          providerTransactionId: null,
          amount: 50000,
          currencyCode: 'COP',
          createdAt: '2026-12-20T10:00:00.000Z',
        },
        {
          salePaymentId: 'sp-2',
          reference: 'REF-101',
          providerTransactionId: null,
          amount: 50000,
          currencyCode: 'COP',
          createdAt: '2026-12-20T10:01:00.000Z',
        },
      ],
    };

    const cloudTenant = seedOllamaTenant({ modelId: 'gpt-oss:120b-cloud' });
    const cloudRes = await aiTiebreak(
      {
        db: cloudTenant.db,
        tenantId: cloudTenant.tenantId,
        siteId: cloudTenant.siteId,
        userId: cloudTenant.userId,
      },
      sampleInput
    );
    expect(cloudRes.ok).toBe(false);
    if (!cloudRes.ok) expect(cloudRes.reason).toBe('ai-provider-error');
    const cloudAudit = cloudTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, cloudTenant.tenantId))
      .all();
    expect(cloudAudit[0]?.errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
    expect(cloudAudit[0]?.costState).toBe('not_incurred');

    const aliasTenant = seedOllamaTenant({ modelId: 'tie-remoto' });
    const aliasRes = await aiTiebreak(
      {
        db: aliasTenant.db,
        tenantId: aliasTenant.tenantId,
        siteId: aliasTenant.siteId,
        userId: aliasTenant.userId,
      },
      sampleInput
    );
    expect(aliasRes.ok).toBe(false);
    const aliasAudit = aliasTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, aliasTenant.tenantId))
      .all();
    expect(aliasAudit[0]?.errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
    expect(aliasAudit[0]?.costState).toBe('not_incurred');

    __ollamaInternals.clearOllamaTagsCache();
    stubTagsFetch(new Error('sin conexión'), postCalls);
    const errorTenant = seedOllamaTenant({ modelId: 'llama3.2' });
    const errRes = await aiTiebreak(
      {
        db: errorTenant.db,
        tenantId: errorTenant.tenantId,
        siteId: errorTenant.siteId,
        userId: errorTenant.userId,
      },
      sampleInput
    );
    expect(errRes.ok).toBe(false);
    if (!errRes.ok) expect(errRes.reason).toBe('ai-provider-error');
    const errAudit = errorTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, errorTenant.tenantId))
      .all();
    expect(errAudit[0]?.errorCode).toBe('PAYMENT_RECONCILIATION_AI_DEGRADED');
    expect(errAudit[0]?.costState).toBe('not_incurred');
    expect(postCalls).toEqual([]);
  });

  it('transcribeAudio responde AI_VOICE_NOT_AVAILABLE para Ollama sin llamar a fetch', async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);
    const tenant = seedOllamaTenant({ modelId: 'gpt-oss:120b-cloud' });

    await expectServerError(
      transcribeAudio(
        {
          db: tenant.db,
          tenantId: tenant.tenantId,
          siteId: tenant.siteId,
          userId: tenant.userId,
        },
        {
          audioBase64: Buffer.from('fake-audio').toString('base64'),
          mimeType: 'audio/webm',
        }
      ),
      'AI_VOICE_NOT_AVAILABLE'
    );
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('preserva AI_OLLAMA_CLOUD_MODEL_REFUSED y costState not_incurred si el fetch protegido rechaza tras expirar la caché en despacho', async () => {
    const logSpy = vi.spyOn(providerError, 'logProviderFailure');
    let nowSpy: { mockRestore(): void } | null = null;
    function stubExpiringLocalToRemote(modelName: string, postCalls: string[]) {
      nowSpy?.mockRestore();
      let fakeNow = Date.now();
      nowSpy = vi.spyOn(Date, 'now').mockImplementation(() => fakeNow);
      let tagsCall = 0;
      const fetchMock = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
        const url =
          typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        if (url.endsWith('/api/tags')) {
          tagsCall += 1;
          if (tagsCall === 1) {
            fakeNow += 10_000;
            return new Response(JSON.stringify({ models: [{ name: modelName }] }), {
              status: 200,
              headers: { 'content-type': 'application/json' },
            });
          }
          return new Response(
            JSON.stringify({
              models: [{ name: modelName, remote_host: 'https://ollama.com:443' }],
            }),
            { status: 200, headers: { 'content-type': 'application/json' } }
          );
        }
        postCalls.push(`${init?.method ?? 'GET'} ${url}`);
        return new Response('{}', { status: 200 });
      });
      vi.stubGlobal('fetch', fetchMock);
    }

    const postCalls: string[] = [];

    // 1. completeAI
    __ollamaInternals.clearOllamaTagsCache();
    stubExpiringLocalToRemote('llama3.2:latest', postCalls);
    const completeTenant = seedOllamaTenant({ modelId: 'llama3.2' });
    await expectServerError(
      completeAI(
        {
          db: completeTenant.db,
          tenantId: completeTenant.tenantId,
          siteId: completeTenant.siteId,
          userId: completeTenant.userId,
        },
        { feature: 'completeTest', prompt: 'hola' }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );
    const completeAudit = completeTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, completeTenant.tenantId))
      .all();
    expect(completeAudit[0]?.errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
    expect(completeAudit[0]?.costState).toBe('not_incurred');
    expect(
      completeTenant.db
        .select()
        .from(aiBudgetReservations)
        .where(eq(aiBudgetReservations.tenantId, completeTenant.tenantId))
        .all()
    ).toHaveLength(0);

    // 2. runCopilotChat
    __ollamaInternals.clearOllamaTagsCache();
    stubExpiringLocalToRemote('llama3.2:latest', postCalls);
    const copilotTenant = seedOllamaTenant({ modelId: 'llama3.2' });
    await expectServerError(
      runCopilotChat(
        {
          db: copilotTenant.db,
          tenantId: copilotTenant.tenantId,
          siteId: copilotTenant.siteId,
          userId: copilotTenant.userId,
        },
        { messages: [{ role: 'user', content: 'ventas de hoy' }] }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );
    const copilotAudit = copilotTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, copilotTenant.tenantId))
      .all();
    expect(copilotAudit[0]?.errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
    expect(copilotAudit[0]?.costState).toBe('not_incurred');

    // 3. extractInvoiceFromImage
    __ollamaInternals.clearOllamaTagsCache();
    stubExpiringLocalToRemote('llava:latest', postCalls);
    const ocrTenant = seedOllamaTenant({ modelId: 'llava' });
    await expectServerError(
      extractInvoiceFromImage(
        {
          db: ocrTenant.db,
          tenantId: ocrTenant.tenantId,
          siteId: ocrTenant.siteId,
          userId: ocrTenant.userId,
        },
        { imageBase64: ONE_PIXEL_PNG_BASE64, mimeType: 'image/png' }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );
    const ocrAudit = ocrTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, ocrTenant.tenantId))
      .all();
    expect(ocrAudit[0]?.errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
    expect(ocrAudit[0]?.costState).toBe('not_incurred');

    // 4. embedText & embedTexts
    __ollamaInternals.clearOllamaTagsCache();
    stubExpiringLocalToRemote('embeddinggemma:latest', postCalls);
    const embedTenant = seedOllamaTenant({ monthlyBudgetUsd: 25 });
    expect(
      await embedText(
        {
          db: embedTenant.db,
          tenantId: embedTenant.tenantId,
          siteId: embedTenant.siteId,
          userId: embedTenant.userId,
          capability: 'semanticSearch',
        },
        'café molido'
      )
    ).toBeNull();
    __ollamaInternals.clearOllamaTagsCache();
    stubExpiringLocalToRemote('embeddinggemma:latest', postCalls);
    expect(
      await embedTexts(
        {
          db: embedTenant.db,
          tenantId: embedTenant.tenantId,
          siteId: embedTenant.siteId,
          userId: embedTenant.userId,
          capability: 'catalogEmbeddings',
        },
        ['café', 'azúcar']
      )
    ).toBeNull();
    const embedAudits = embedTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, embedTenant.tenantId))
      .all();
    expect(embedAudits).toHaveLength(2);
    for (const row of embedAudits) {
      expect(row.errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
      expect(row.costState).toBe('not_incurred');
    }

    // 5. parseVoiceCartCommand
    __ollamaInternals.clearOllamaTagsCache();
    stubExpiringLocalToRemote('llama3.2:latest', postCalls);
    const voiceTenant = seedOllamaTenant({ modelId: 'llama3.2' });
    await expectServerError(
      parseVoiceCartCommand(
        {
          db: voiceTenant.db,
          tenantId: voiceTenant.tenantId,
          siteId: voiceTenant.siteId,
          userId: voiceTenant.userId,
        },
        { transcript: 'agrega dos leches' }
      ),
      'AI_OLLAMA_CLOUD_MODEL_REFUSED'
    );
    const voiceAudit = voiceTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, voiceTenant.tenantId))
      .all();
    expect(voiceAudit[0]?.errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
    expect(voiceAudit[0]?.costState).toBe('not_incurred');

    // 6. aiTiebreak
    __ollamaInternals.clearOllamaTagsCache();
    stubExpiringLocalToRemote('llama3.2:latest', postCalls);
    const tieTenant = seedOllamaTenant({ modelId: 'llama3.2' });
    const tieRes = await aiTiebreak(
      {
        db: tieTenant.db,
        tenantId: tieTenant.tenantId,
        siteId: tieTenant.siteId,
        userId: tieTenant.userId,
      },
      {
        statementReference: 'REF-100',
        statementAmount: 50000,
        statementCurrency: 'COP',
        statementCreatedAt: '2026-12-20T10:00:00.000Z',
        candidates: [
          {
            salePaymentId: 'sp-1',
            reference: 'REF-100',
            providerTransactionId: null,
            amount: 50000,
            currencyCode: 'COP',
            createdAt: '2026-12-20T10:00:00.000Z',
          },
          {
            salePaymentId: 'sp-2',
            reference: 'REF-101',
            providerTransactionId: null,
            amount: 50000,
            currencyCode: 'COP',
            createdAt: '2026-12-20T10:01:00.000Z',
          },
        ],
      }
    );
    expect(tieRes.ok).toBe(false);
    const tieAudit = tieTenant.db
      .select()
      .from(aiAuditLog)
      .where(eq(aiAuditLog.tenantId, tieTenant.tenantId))
      .all();
    expect(tieAudit[0]?.errorCode).toBe('AI_OLLAMA_CLOUD_MODEL_REFUSED');
    expect(tieAudit[0]?.costState).toBe('not_incurred');

    expect(logSpy).not.toHaveBeenCalled();
    expect(postCalls).toEqual([]);
  });
});
