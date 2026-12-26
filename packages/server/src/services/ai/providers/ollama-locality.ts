/** Local-only enforcement for Ollama: blocks cloud tags/hosts and verifies `/api/tags` fail-closed. */
import {
  canonicalOllamaModelName,
  isOllamaCloudHost,
  isOllamaCloudModelName,
} from '@puntovivo/shared/ollama-model';

import { throwServerError } from '../../../lib/errorCodes.js';

export type OllamaModelLocality = 'local' | 'remote' | 'absent' | 'invalid';

export type OllamaFetchFn = (
  input: string | URL | Request,
  init?: RequestInit
) => Promise<Response>;

const MAX_TAGS_RESPONSE_BYTES = 5 * 1024 * 1024;
const TAGS_FETCH_TIMEOUT_MS = 5_000;
const TAGS_CACHE_TTL_MS = 5_000;
const MAX_CACHED_BASE_URLS = 8;

interface CachedTagsSnapshot {
  fetchedAt: number;
  payload: { models: unknown[] };
}

const tagsCache = new Map<string, CachedTagsSnapshot>();

function setCachedTags(baseUrl: string, fetchedAt: number, payload: { models: unknown[] }): void {
  tagsCache.delete(baseUrl);
  while (tagsCache.size >= MAX_CACHED_BASE_URLS) {
    const oldestKey = tagsCache.keys().next().value;
    if (oldestKey === undefined) break;
    tagsCache.delete(oldestKey);
  }
  tagsCache.set(baseUrl, { fetchedAt, payload });
}

export function clearOllamaTagsCache(): void {
  tagsCache.clear();
}

export function throwOllamaCloudModelRefused(modelId: string): never {
  return throwServerError({
    trpcCode: 'BAD_REQUEST',
    errorCode: 'AI_OLLAMA_CLOUD_MODEL_REFUSED',
    message: `Ollama cloud model "${modelId}" is refused; Ollama is configured for local execution only.`,
    details: { model: modelId },
  });
}

/**
 * Validates that `rawBaseUrl` uses `http:` or `https:` and strips trailing
 * slashes so `buildClient` and `/api/tags` share one canonical cache key.
 */
export function normalizeOllamaBaseUrl(rawBaseUrl: string): string {
  const trimmed = rawBaseUrl.trim();
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error('Invalid Ollama base URL');
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    throw new Error('Unsupported Ollama base URL protocol');
  }
  if (parsed.username || parsed.password) {
    throw new Error('Ollama base URL must not contain credentials');
  }
  if (parsed.search || parsed.hash || trimmed.includes('?') || trimmed.includes('#')) {
    throw new Error('Ollama base URL must not contain query or fragment');
  }
  return `${parsed.origin}${parsed.pathname.replace(/\/+$/, '')}`;
}

/**
 * Synchronous zero-network check run before constructing any Ollama SDK model
 * or touching `/api/tags`. Refuses cloud tags and `ollama.com` hosts, and
 * rejects non-HTTP(S) schemes.
 */
export function assertOllamaLocalConfig(modelId: string, rawBaseUrl: string): string {
  if (isOllamaCloudModelName(modelId) || isOllamaCloudHost(rawBaseUrl)) {
    throwOllamaCloudModelRefused(modelId);
  }
  return normalizeOllamaBaseUrl(rawBaseUrl);
}

function nonEmptyTrimmedString(value: unknown): string | null {
  if (typeof value !== 'string') return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function stripTrailingLocalForRemoteLookup(canonical: string): string | null {
  let stripped = canonical;
  while (stripped.endsWith(':local') && stripped.length > ':local'.length) {
    stripped = stripped.slice(0, -':local'.length);
  }
  if (stripped === canonical) return null;
  return canonicalOllamaModelName(stripped);
}

/**
 * Classifies `modelId` against an Ollama `/api/tags` JSON payload.
 * Fails closed: any matching entry advertising `remote_host`, `remote_model`,
 * or a cloud tag classifies the model as `'remote'`.
 */
export function classifyOllamaModelInTags(modelId: string, payload: unknown): OllamaModelLocality {
  if (
    payload === null ||
    typeof payload !== 'object' ||
    Array.isArray(payload) ||
    !Array.isArray((payload as { models?: unknown }).models)
  ) {
    return 'invalid';
  }
  if (isOllamaCloudModelName(modelId)) {
    return 'remote';
  }

  const target = canonicalOllamaModelName(modelId);
  if (target.length === 0) return 'absent';
  const remoteAliasTarget = stripTrailingLocalForRemoteLookup(target);
  const canApproveLocal = !target.includes('@') && !target.endsWith('/');

  let matchedLocal = false;
  for (const entry of (payload as { models: unknown[] }).models) {
    if (entry === null || typeof entry !== 'object' || Array.isArray(entry)) {
      continue;
    }
    const record = entry as Record<string, unknown>;
    const candidates: string[] = [];
    const name = nonEmptyTrimmedString(record.name);
    if (name !== null) candidates.push(name);
    const model = nonEmptyTrimmedString(record.model);
    if (model !== null) candidates.push(model);

    const exactMatch = candidates.some(candidate => canonicalOllamaModelName(candidate) === target);
    const remoteAliasMatch =
      remoteAliasTarget !== null &&
      candidates.some(candidate => canonicalOllamaModelName(candidate) === remoteAliasTarget);
    if (!exactMatch && !remoteAliasMatch) continue;

    const hasRemoteHost = nonEmptyTrimmedString(record.remote_host) !== null;
    const hasRemoteModel = nonEmptyTrimmedString(record.remote_model) !== null;
    const hasCloudCandidate = candidates.some(candidate => isOllamaCloudModelName(candidate));
    if (hasRemoteHost || hasRemoteModel || hasCloudCandidate) {
      return 'remote';
    }
    if (exactMatch && canApproveLocal) {
      matchedLocal = true;
    }
  }

  return matchedLocal ? 'local' : 'absent';
}

async function readBoundedResponseText(response: Response, maxBytes: number): Promise<string> {
  const contentLengthHeader = response.headers?.get?.('content-length');
  if (contentLengthHeader) {
    const declaredBytes = Number(contentLengthHeader);
    if (Number.isFinite(declaredBytes) && declaredBytes > maxBytes) {
      await response.body?.cancel().catch(() => {});
      throw new Error('Ollama /api/tags response exceeded size limit');
    }
  }

  if (response.body) {
    const reader = response.body.getReader();
    const decoder = new TextDecoder('utf-8');
    let totalBytes = 0;
    let text = '';
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        totalBytes += value.byteLength;
        if (totalBytes > maxBytes) {
          await reader.cancel().catch(() => {});
          throw new Error('Ollama /api/tags response exceeded size limit');
        }
        text += decoder.decode(value, { stream: true });
      }
      text += decoder.decode();
      return text;
    } finally {
      reader.releaseLock();
    }
  }

  const text = await response.text();
  if (Buffer.byteLength(text, 'utf8') > maxBytes) {
    throw new Error('Ollama /api/tags response exceeded size limit');
  }
  return text;
}

export async function verifyOllamaModelLocality(
  modelId: string,
  options: {
    baseUrl: string;
    signal?: AbortSignal | undefined;
    fetchFn?: OllamaFetchFn | undefined;
    nowMs?: number | undefined;
  }
): Promise<void> {
  if (options.signal?.aborted) {
    throw options.signal.reason;
  }
  const normalizedBaseUrl = assertOllamaLocalConfig(modelId, options.baseUrl);
  const now = options.nowMs ?? Date.now();

  const cached = tagsCache.get(normalizedBaseUrl);
  if (cached && now >= cached.fetchedAt && now - cached.fetchedAt < TAGS_CACHE_TTL_MS) {
    const cachedClassification = classifyOllamaModelInTags(modelId, cached.payload);
    if (cachedClassification === 'local') {
      return;
    }
    if (cachedClassification === 'remote') {
      throwOllamaCloudModelRefused(modelId);
    }
    // Absent models force a fresh /api/tags fetch so newly pulled models work
    // immediately without caching negative lookups.
  }

  const timeoutSignal = AbortSignal.timeout(TAGS_FETCH_TIMEOUT_MS);
  const requestSignal = options.signal
    ? AbortSignal.any([options.signal, timeoutSignal])
    : timeoutSignal;

  const fetchImpl: OllamaFetchFn = options.fetchFn ?? globalThis.fetch;
  let response: Response;
  try {
    response = await fetchImpl(`${normalizedBaseUrl}/api/tags`, {
      method: 'GET',
      redirect: 'error',
      signal: requestSignal,
    });
  } catch (error) {
    if (options.signal?.aborted) {
      throw options.signal.reason;
    }
    throw new Error('Ollama /api/tags request failed', { cause: error });
  }

  if (response.status !== 200) {
    await response.body?.cancel().catch(() => {});
    throw new Error('Ollama /api/tags returned non-200 status');
  }

  let rawText: string;
  try {
    rawText = await readBoundedResponseText(response, MAX_TAGS_RESPONSE_BYTES);
  } catch (error) {
    if (options.signal?.aborted) {
      throw options.signal.reason;
    }
    throw error;
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(rawText);
  } catch {
    throw new Error('Ollama /api/tags returned invalid JSON');
  }

  const classification = classifyOllamaModelInTags(modelId, parsed);
  if (classification === 'invalid') {
    throw new Error('Ollama /api/tags returned invalid payload');
  }

  setCachedTags(normalizedBaseUrl, now, {
    models: (parsed as { models: unknown[] }).models,
  });

  if (classification === 'remote') {
    throwOllamaCloudModelRefused(modelId);
  }
  if (classification === 'absent') {
    throw new Error('Ollama model is not installed in /api/tags');
  }
}

/**
 * Wraps the fetch function handed to `ollama-ai-provider-v2` so even a direct
 * SDK call verifies `/api/tags` locality and refuses HTTP redirects before
 * transmitting any business payload.
 */
export function createGuardedOllamaFetch(
  baseUrl: string,
  modelId: string,
  fetchFn?: OllamaFetchFn | undefined
): OllamaFetchFn {
  return async (input, init) => {
    const signal =
      init?.signal ??
      (typeof Request !== 'undefined' && input instanceof Request ? input.signal : undefined);
    await verifyOllamaModelLocality(modelId, {
      baseUrl,
      signal: signal ?? undefined,
      fetchFn,
    });
    const delegate: OllamaFetchFn = fetchFn ?? globalThis.fetch;
    return delegate(input, { ...init, redirect: 'error' });
  };
}

export const __ollamaLocalityInternals = {
  MAX_TAGS_RESPONSE_BYTES,
  TAGS_FETCH_TIMEOUT_MS,
  TAGS_CACHE_TTL_MS,
  MAX_CACHED_BASE_URLS,
};
