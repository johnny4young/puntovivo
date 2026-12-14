/**
 * co-pilot chat orchestration.
 *
 * The public `runCopilotChat` entrypoint (called from `routers/ai/copilot.ts`)
 * plus the provider/budget resolution, the AI-SDK usage parsing (Anthropic
 * nests cache tokens; OpenAI flattens them), and the error-code mapping. Wires
 * the prompt builders + the tenant-scoped `runReadOnlySQL` tool into a single
 * `generateText` call, then records one audit-log row per call. Split out of
 * `copilot.ts` ().
 *
 * @module services/ai/copilot/chat
 */
import type { ProviderOptions } from '@ai-sdk/provider-utils';
import { TRPCError } from '@trpc/server';
import { z } from 'zod';

import {
  ServerErrorWithCode,
  throwServerError,
  type ServerErrorCode,
} from '../../../lib/errorCodes.js';

import { recordCall } from '../auditLog.js';
import { reserveAiBudget } from '../budget.js';
import type { AiBudgetReservation } from '../budget.js';
import { AI_CALL_DEADLINE_MS } from '../deadline.js';
import { isDefinitiveProviderRejection } from '../provider-rejection.js';
import { resolveAISettings, settleCompletion, toBillableTokenUsage } from '../client.js';
import type { AIInvocationContext, ProviderFactory } from '../client.js';
import { logProviderFailure } from '../provider-error.js';
import { getProvider } from '../providers/registry.js';
import type { AIProvider } from '../providers/types.js';
import type { AISettings } from '../types.js';

import { ALLOWED_TABLES, RESULT_ROW_LIMIT, SQL_MAX_LENGTH } from './constants.js';
import { resolveWindow, validateModelAnalyticsSQL } from './sql.js';
import { createCopilotSnapshot } from './snapshot.js';
import { resolveCopilotQuotaSites } from './scope.js';
import {
  buildContextBlock,
  buildPrompt,
  buildSystemPrompt,
  injectContextIntoMessages,
} from './prompts.js';
import type {
  CopilotChatInput,
  CopilotChatResult,
  CopilotRunOptions,
  CopilotSQLResult,
  UsageShape,
} from './types.js';

const defaultFactory: ProviderFactory = (id: AISettings['providerId']) => getProvider(id);

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === 'object' && value !== null ? (value as Record<string, unknown>) : null;
}

function usageNumber(value: unknown): number {
  if (typeof value === 'number' && Number.isFinite(value)) {
    return value;
  }
  const record = asRecord(value);
  if (record) {
    const total = record.total;
    return typeof total === 'number' && Number.isFinite(total) ? total : 0;
  }
  return 0;
}

/** A counter is known only when it is a finite, non-negative token count. */
function isKnownUsageCount(value: unknown): boolean {
  const total = asRecord(value)?.total ?? value;
  return typeof total === 'number' && Number.isFinite(total) && total >= 0;
}

function usageNestedNumber(value: unknown, key: string): number {
  const record = asRecord(value);
  if (!record) {
    return 0;
  }
  const nested = record[key];
  return typeof nested === 'number' && Number.isFinite(nested) ? nested : 0;
}

function readUsageCounters(usage: UsageShape) {
  const inputTokens = usageNumber(usage.inputTokens);
  const inputRecord = asRecord(usage.inputTokens);
  const detailsRecord = asRecord(usage.inputTokenDetails);
  const cacheReadTokens =
    usageNestedNumber(inputRecord, 'cacheRead') ||
    usageNestedNumber(detailsRecord, 'cacheReadTokens');
  const cacheWriteTokens =
    usageNestedNumber(inputRecord, 'cacheWrite') ||
    usageNestedNumber(detailsRecord, 'cacheWriteTokens');
  const noCacheTokens =
    usageNestedNumber(inputRecord, 'noCache') ||
    usageNestedNumber(detailsRecord, 'noCacheTokens') ||
    Math.max(inputTokens - cacheReadTokens - cacheWriteTokens, 0);
  return {
    inputTokens,
    outputTokens: usageNumber(usage.outputTokens),
    cacheReadTokens,
    cacheWriteTokens,
    noCacheTokens,
  };
}

function serverErrorCodeFrom(error: unknown): ServerErrorCode {
  if (error instanceof TRPCError && error.cause instanceof ServerErrorWithCode) {
    return error.cause.errorCode;
  }
  if (error instanceof Error && error.cause instanceof ServerErrorWithCode) {
    return error.cause.errorCode;
  }
  return 'AI_PROVIDER_ERROR';
}

async function resolveConfiguredProvider(
  ctx: AIInvocationContext,
  factory: ProviderFactory
): Promise<{ provider: AIProvider; modelId: string; settings: AISettings }> {
  const settings = await resolveAISettings(ctx.db, ctx.tenantId);
  if (!settings.enabled) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'AI_DISABLED',
      message: 'AI features are disabled for this tenant',
    });
  }

  const provider = factory(settings.providerId);
  if (!provider.isConfigured()) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'AI_PROVIDER_ERROR',
      message: `Provider ${provider.id} is not configured (set the API key env var)`,
    });
  }
  if (settings.monthlyBudgetUsd <= 0) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'AI_BUDGET_EXCEEDED',
      message: 'AI monthly budget is zero',
    });
  }
  return {
    provider,
    modelId: settings.modelId ?? provider.defaultModelId,
    settings,
  };
}

export async function runCopilotChat(
  ctx: AIInvocationContext,
  input: CopilotChatInput,
  options: CopilotRunOptions = {}
): Promise<CopilotChatResult> {
  const now = options.now ?? new Date();
  const window = resolveWindow(input.context, now);
  const factory = options.factory ?? defaultFactory;
  const { provider, modelId, settings } = await resolveConfiguredProvider(ctx, factory);
  const responseMode = settings.features?.copilot.responseMode ?? 'guided';
  // An explicit body site filters the snapshot. A missing/null body site is
  // tenant-wide even when the UI has a selected site in the request header.
  const promptSiteId = input.context?.siteId ?? ctx.siteId;
  // Scope preparation can fail before any provider dispatch. Keep its
  // zero-usage failure audit, without attributing an unauthorized body site.
  let auditSiteId: string | null = null;
  let scopeSiteIds: string[] = [];
  const startedAt = Date.now();
  const sqlCapture: {
    results: CopilotSQLResult[];
    attempts: number;
    overLimit: boolean;
    rejected: boolean;
  } = {
    results: [],
    attempts: 0,
    overLimit: false,
    rejected: false,
  };
  let consumedUsage: {
    inputTokens: number;
    outputTokens: number;
    cacheReadTokens: number;
    cacheWriteTokens: number;
    costUsd: number;
  } | null = null;
  let reservation: AiBudgetReservation | null = null;
  // Set once the dispatch gate is reached: a client abort, kernel denial or
  // admission failure is not a call and writes no audit row (matching the
  // generic pipeline).
  let admissionAttempted = false;
  // Multi-step chats dispatch one provider request per step. Once any step
  // has returned, a later definitive rejection no longer proves the chat
  // was free.
  let completedModelCalls = 0;
  // Counters observed on the response, kept on the audit even when the usage
  // cannot be priced (the generic pipeline retains them the same way).
  let observedUsage: {
    inputTokens: number;
    outputTokens: number;
    cacheReadTokens: number;
    cacheWriteTokens: number;
  } | null = null;

  let snapshot: Awaited<ReturnType<typeof createCopilotSnapshot>> | undefined;
  try {
    scopeSiteIds =
      options.scopeSiteIds ??
      (await resolveCopilotQuotaSites(ctx.db, ctx.tenantId, input.context?.siteId));
    auditSiteId = input.context?.siteId ?? null;
    // Skip the snapshot load entirely when the client has already gone.
    ctx.abortSignal?.throwIfAborted();
    snapshot = await createCopilotSnapshot(ctx.db, ctx.tenantId, input.context, now, scopeSiteIds);
    const protectedSnapshot = snapshot;
    const providerOptions = provider.cacheControlForSystemPrompt();
    const contextBlock = buildContextBlock(window, promptSiteId);
    const messagesWithContext = injectContextIntoMessages(
      input.messages.map(message => ({
        ...message,
        content: protectedSnapshot.redact(message.content),
      })),
      contextBlock
    );
    await provider.ensureReady?.();
    const { generateText, hasToolCall, isStepCount, tool } = await import('ai');
    const model = provider.languageModel(modelId);
    const prompt = buildPrompt(messagesWithContext);
    admissionAttempted = true;
    // The client signal only cancels undispatched work (see
    // AIInvocationContext.abortSignal); check it before taking the hold.
    ctx.abortSignal?.throwIfAborted();
    reservation = reserveAiBudget(ctx.db, ctx.tenantId, now, { copilotSiteIds: scopeSiteIds });
    const result = await generateText({
      model,
      instructions: buildSystemPrompt(responseMode),
      prompt,
      // A client abort never reaches a dispatched call (admission-only signal):
      // it runs to this deadline and settles its known cost.
      timeout: { totalMs: AI_CALL_DEADLINE_MS },
      maxRetries: 0,
      onLanguageModelCallEnd: () => {
        completedModelCalls += 1;
      },
      tools: {
        getCurrentSiteContext: tool({
          description: 'Return the active site and bounded analytics window for this chat.',
          inputSchema: z.object({}),
          execute: async () => ({
            siteId: promptSiteId,
            window,
            allowedTables: Array.from(ALLOWED_TABLES),
            resultRowLimit: RESULT_ROW_LIMIT,
          }),
        }),
        runReadOnlySQL: tool({
          description:
            'Run one read-only SELECT query against tenant-scoped sales analytics snapshot tables. CTEs are unsupported.',
          inputSchema: z.object({
            query: z.string().min(1).max(SQL_MAX_LENGTH),
          }),
          execute: async ({ query }) => {
            sqlCapture.attempts += 1;
            if (sqlCapture.attempts > 5) {
              sqlCapture.overLimit = true;
              return { error: 'At most five analytics queries are supported per response' };
            }
            try {
              const sqlResult = protectedSnapshot.query(validateModelAnalyticsSQL(query));
              sqlCapture.results.push(sqlResult);
              return sqlResult;
            } catch (error) {
              // The SDK hands tool errors back to the model as a tool-error
              // part instead of throwing, so remember the rejection here.
              sqlCapture.rejected = true;
              throw error;
            }
          },
        }),
      },
      stopWhen:
        responseMode === 'verified'
          ? [hasToolCall('runReadOnlySQL'), isStepCount(5)]
          : isStepCount(5),
      maxOutputTokens: 700,
      ...(providerOptions !== undefined
        ? { providerOptions: providerOptions as ProviderOptions }
        : {}),
    });

    const usage = result.usage as UsageShape;
    const { inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens, noCacheTokens } =
      readUsageCounters(usage);
    // Negative counters cannot be persisted as a known cost, and a missing
    // input/output counter must not be priced as a free half of the call.
    const hasUsableUsage =
      isKnownUsageCount(usage.inputTokens) &&
      isKnownUsageCount(usage.outputTokens) &&
      [cacheReadTokens, cacheWriteTokens, noCacheTokens].every(count => count >= 0);
    observedUsage = {
      inputTokens: Math.max(inputTokens, 0),
      outputTokens: Math.max(outputTokens, 0),
      cacheReadTokens: Math.max(cacheReadTokens, 0),
      cacheWriteTokens: Math.max(cacheWriteTokens, 0),
    };
    if (
      provider.id !== 'ollama' &&
      (!hasUsableUsage || inputTokens + outputTokens + cacheReadTokens + cacheWriteTokens <= 0)
    ) {
      throwServerError({
        trpcCode: 'BAD_GATEWAY',
        errorCode: 'AI_PROVIDER_ERROR',
        message: 'Co-pilot provider returned no billable usage',
      });
    }
    // result.usage sums every step, but each step is its own provider request
    // and is priced on its own (Haiku 5.5 picks its tier per prompt).
    const steps = result.steps as ReadonlyArray<{ usage: unknown }> | undefined;
    const stepUsages =
      steps !== undefined && steps.length > 0
        ? steps.map(entry => readUsageCounters(entry.usage as UsageShape))
        : [{ inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens, noCacheTokens }];
    const costUsd = stepUsages.reduce(
      (total, counters) =>
        total +
        provider.pricing.calculateCostUsd(
          modelId,
          toBillableTokenUsage({
            inputTokens: counters.inputTokens,
            outputTokens: counters.outputTokens,
            inputTokenDetails: {
              noCacheTokens: counters.noCacheTokens,
              cacheReadTokens: counters.cacheReadTokens,
              cacheWriteTokens: counters.cacheWriteTokens,
            },
          })
        ),
      0
    );
    if (!Number.isFinite(costUsd) || costUsd < 0) {
      throwServerError({
        trpcCode: 'BAD_GATEWAY',
        errorCode: 'AI_PROVIDER_ERROR',
        message: 'Co-pilot provider usage could not be priced',
      });
    }
    consumedUsage = { inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens, costUsd };

    if (sqlCapture.overLimit) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'AI_COPILOT_SQL_REJECTED',
        message: 'The request needs too many queries; narrow the analytics question',
      });
    }

    const sqlResult = sqlCapture.results.at(-1);
    if (!sqlResult) {
      // A rejected model query is a request-scope problem, not a provider
      // outage; keep the stable SQL code so the UI asks for a narrower question.
      throwServerError(
        sqlCapture.rejected
          ? {
              trpcCode: 'BAD_REQUEST',
              errorCode: 'AI_COPILOT_SQL_REJECTED',
              message: 'Copilot analytics SQL was rejected; narrow the analytics question',
            }
          : {
              trpcCode: 'BAD_GATEWAY',
              errorCode: 'AI_PROVIDER_ERROR',
              message: 'Copilot requires a validated SQL result',
            }
      );
    }
    const durationMs = Date.now() - startedAt;

    const { id: auditLogId } = settleCompletion(
      ctx.db,
      reservation,
      {
        tenantId: ctx.tenantId,
        siteId: auditSiteId,
        scopeSiteIds: auditSiteId === null ? scopeSiteIds : null,
        userId: ctx.userId,
        feature: 'copilot',
        responseMode,
        providerId: provider.id,
        modelId,
        inputTokens,
        outputTokens,
        cacheReadTokens,
        cacheWriteTokens,
        costUsd,
        costState: provider.id === 'ollama' ? 'local_zero' : 'estimated',
        durationMs,
        errorCode: null,
      },
      false
    );

    return {
      ...sqlResult,
      answer: '',
      queries: sqlCapture.results,
      responseMode,
      costUsd,
      durationMs,
      provider: provider.id,
      model: modelId,
      auditLogId,
    };
  } catch (error) {
    // A disconnected request cancelled before admission cannot have reached
    // the provider; it must not create a usage row or unknown-cost hold. Only
    // the cancellation itself is rethrown: any other failure keeps the
    // sanitized path below even if the client has gone.
    if (reservation === null && ctx.abortSignal?.aborted && error === ctx.abortSignal.reason) {
      throw error;
    }
    const errorCode = serverErrorCodeFrom(error);
    // A pre-inference provider rejection (4xx) or a connection that was never
    // established proves no billable work; any other post-dispatch failure
    // without priced usage keeps an unknown-cost hold.
    const notIncurred =
      reservation !== null &&
      consumedUsage === null &&
      completedModelCalls === 0 &&
      isDefinitiveProviderRejection(error);
    const uncertainRemoteCost =
      reservation !== null && consumedUsage === null && provider.id !== 'ollama' && !notIncurred;
    const costState: 'local_zero' | 'estimated' | 'unknown' | 'not_incurred' =
      provider.id === 'ollama'
        ? 'local_zero'
        : consumedUsage
          ? 'estimated'
          : notIncurred
            ? 'not_incurred'
            : 'unknown';
    const audit = {
      tenantId: ctx.tenantId,
      siteId: auditSiteId,
      scopeSiteIds: auditSiteId === null ? scopeSiteIds : null,
      userId: ctx.userId,
      feature: 'copilot',
      responseMode,
      providerId: provider.id,
      modelId,
      inputTokens: observedUsage?.inputTokens ?? 0,
      outputTokens: observedUsage?.outputTokens ?? 0,
      cacheReadTokens: observedUsage?.cacheReadTokens ?? 0,
      cacheWriteTokens: observedUsage?.cacheWriteTokens ?? 0,
      costUsd: consumedUsage?.costUsd ?? 0,
      costState,
      durationMs: Date.now() - startedAt,
      errorCode,
    };
    // Only locally constructed domain errors carry our stable code. An SDK
    // can also throw a TRPCError, whose message is untrusted provider data.
    const isDomainError = error instanceof TRPCError && error.cause instanceof ServerErrorWithCode;
    if (!isDomainError) {
      // Log before settling: a settlement failure throws its own sanitized
      // error and must not hide the provider failure from operators.
      logProviderFailure(error, {
        tenantId: ctx.tenantId,
        feature: 'copilot',
        providerId: provider.id,
        modelId,
        errorCode: 'AI_PROVIDER_ERROR',
      });
    }
    if (reservation) {
      // Throws a sanitized AI_PROVIDER_ERROR (and logs) if the kernel cannot
      // record the call; the hold is then kept for orphan recovery.
      settleCompletion(ctx.db, reservation, audit, uncertainRemoteCost);
    } else if (!admissionAttempted) {
      await recordCall(ctx.db, { ...audit, costState: 'not_incurred' });
    }

    if (isDomainError) {
      throw error;
    }
    return throwServerError({
      trpcCode: 'BAD_GATEWAY',
      errorCode: 'AI_PROVIDER_ERROR',
      message: 'AI provider call failed',
    });
  } finally {
    snapshot?.close();
  }
}
