/**
 * Shared types for the AI foundation.
 *
 * @module services/ai/types
 */
import type { AIProviderId } from './providers/types.js';

/** Stable feature label persisted in `ai_audit_log.feature`. */
export type AIFeature =
  | 'completeTest'
  | 'copilot'
  | 'autoCategorize'
  | 'embeddings'
  | 'semanticSearch'
  | 'catalogEmbeddings'
  | 'invoiceOcr'
  | 'invoiceLineMatch'
  | 'voiceProductMatch'
  | 'paymentReconciliation';

export interface AICompletionInput {
  feature: AIFeature;
  /** Optional system prompt; provider-specific cache markers are
   * applied automatically by the pipeline when supported. */
  system?: string;
  prompt: string;
  /** Override; defaults to `settings.modelId ?? provider.defaultModelId`. */
  modelId?: string;
  maxOutputTokens?: number;
}

export interface AICompletionResult {
  text: string;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  costUsd: number;
  durationMs: number;
  provider: AIProviderId;
  model: string;
  auditLogId: string;
}

/** Controls whether Co-pilot adds a generated explanation after querying data. */
export type CopilotResponseMode = 'guided' | 'verified';

export interface AIFeatureFlags {
  copilot: { enabled: boolean; responseMode: CopilotResponseMode };
  anomalies: {
    enabled: boolean;
    /** Lower bound for surfacing — only show alerts at or above this band. */
    alertSeverityThreshold: 'media' | 'alta';
  };
  semanticSearch: { enabled: boolean };
  invoiceOcr: {
    enabled: boolean;
    provider: 'textract' | 'docai' | 'azure';
  };
  privacy: {
    /** Legacy capability field: universal redaction is not provided by AI features. */
    piiRedaction: false;
    modelLocation: 'us' | 'on-prem';
  };
}

export const DEFAULT_AI_FEATURE_FLAGS: AIFeatureFlags = {
  copilot: { enabled: false, responseMode: 'guided' },
  anomalies: { enabled: false, alertSeverityThreshold: 'media' },
  semanticSearch: { enabled: false },
  invoiceOcr: { enabled: false, provider: 'textract' },
  privacy: { piiRedaction: false, modelLocation: 'us' },
};

/**
 * Resolved AI configuration for a tenant. Read with `resolveAISettings`
 * from `tenants.settings.ai`; write via the `ai.settings.update` tRPC
 * mutation.
 */
export interface AISettings {
  enabled: boolean;
  monthlyBudgetUsd: number;
  /** null = use `DEFAULT_PROVIDER_ID`. */
  providerId: AIProviderId | null;
  /** null = use `provider.defaultModelId`. */
  modelId: string | null;
  /** Set when a retired model id was automatically migrated back to the provider default. */
  retiredModelMigratedFrom?: string | null | undefined;
  /** Per-feature opt-in flags. Added 2026-05-15. */
  // explicit `| undefined` on optional features field.
  features?: AIFeatureFlags | undefined;
}

/** Defaults applied to a tenant that has no `ai` block in settings yet. */
export const DEFAULT_AI_SETTINGS: AISettings = {
  enabled: false,
  monthlyBudgetUsd: 0,
  providerId: null,
  modelId: null,
  features: DEFAULT_AI_FEATURE_FLAGS,
};
