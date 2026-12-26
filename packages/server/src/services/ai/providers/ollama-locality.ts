/** Local-only enforcement for Ollama: blocks cloud tags/hosts and verifies `/api/tags` fail-closed. */
import { setTimeout as sleep } from 'node:timers/promises';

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
/** Backoff while the daemon restarts; every attempt shares `TAGS_FETCH_TIMEOUT_MS`. */
export const TAGS_RETRY_DELAYS_MS: readonly number[] = [250, 500, 1_000, 2_000];

/** Last verified snapshot; the process talks to a single Ollama base URL. */
let tagsCache: { baseUrl: string; fetchedAt: number; payload: unknown } | null = null;
let lastTagsRequest = 0;
/** Requests up to this one may no longer write the cache: a newer one did, or it was cleared. */
let supersededTagsRequest = 0;

export function clearOllamaTagsCache(): void {
  tagsCache = null;
  supersededTagsRequest = lastTagsRequest;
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

/** Returns null when the body exceeds `maxBytes`. */
async function readBoundedResponseText(
  response: Response,
  maxBytes: number
): Promise<string | null> {
  const reader = response.body?.getReader();
  if (!reader) return '';
  const chunks: Uint8Array[] = [];
  let totalBytes = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      totalBytes += value.byteLength;
      if (totalBytes > maxBytes) return null;
      chunks.push(value);
    }
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
  return Buffer.concat(chunks, totalBytes).toString('utf8');
}

/**
 * Reads `/api/tags` once. Network failures and 5xx answers surface as retryable
 * `APICallError`s, so the AI SDK also retries them when the guarded fetch throws.
 */
async function fetchTagsPayload(
  baseUrl: string,
  fetchImpl: OllamaFetchFn,
  signal: AbortSignal
): Promise<unknown> {
  const url = `${baseUrl}/api/tags`;
  let status: number;
  let rawText: string | null = null;
  try {
    const response = await fetchImpl(url, { method: 'GET', redirect: 'error', signal });
    status = response.status;
    if (status === 200) {
      rawText = await readBoundedResponseText(response, MAX_TAGS_RESPONSE_BYTES);
    } else {
      await response.body?.cancel().catch(() => {});
    }
  } catch (error) {
    const { APICallError } = await import('@ai-sdk/provider');
    throw new APICallError({
      message: 'Ollama /api/tags request failed',
      url,
      requestBodyValues: {},
      cause: error,
      isRetryable: !signal.aborted,
    });
  }
  if (status !== 200) {
    const { APICallError } = await import('@ai-sdk/provider');
    throw new APICallError({
      message: 'Ollama /api/tags returned non-200 status',
      url,
      requestBodyValues: {},
      statusCode: status,
      isRetryable: status >= 500,
    });
  }
  if (rawText === null) throw new Error('Ollama /api/tags response exceeded size limit');
  try {
    return JSON.parse(rawText);
  } catch {
    throw new Error('Ollama /api/tags returned invalid JSON');
  }
}

function isRetryableTagsFailure(error: unknown): boolean {
  return error instanceof Error && 'isRetryable' in error && error.isRetryable === true;
}

export async function verifyOllamaModelLocality(
  modelId: string,
  options: {
    baseUrl: string;
    signal?: AbortSignal | undefined;
    fetchFn?: OllamaFetchFn | undefined;
    nowMs?: number | undefined;
    /** Waits between attempts after a transient failure; none by default. */
    retryDelaysMs?: readonly number[] | undefined;
  }
): Promise<void> {
  if (options.signal?.aborted) {
    throw options.signal.reason;
  }
  const normalizedBaseUrl = assertOllamaLocalConfig(modelId, options.baseUrl);
  const currentTime = () => options.nowMs ?? Date.now();
  const now = currentTime();

  const cached = tagsCache?.baseUrl === normalizedBaseUrl ? tagsCache : null;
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
  const retryDelaysMs = options.retryDelaysMs ?? [];
  let parsed: unknown;
  let request: number;
  let fetchedAt: number;
  for (let attempt = 0; ; attempt += 1) {
    lastTagsRequest += 1;
    request = lastTagsRequest;
    fetchedAt = currentTime();
    try {
      parsed = await fetchTagsPayload(normalizedBaseUrl, fetchImpl, requestSignal);
      break;
    } catch (error) {
      const delayMs = retryDelaysMs[attempt];
      if (delayMs !== undefined && !requestSignal.aborted && isRetryableTagsFailure(error)) {
        // An abort only ends the wait early; the check below decides what to throw.
        await sleep(delayMs, undefined, { signal: requestSignal }).catch(() => {});
        if (!requestSignal.aborted) continue;
      }
      if (options.signal?.aborted) throw options.signal.reason;
      throw error;
    }
  }

  const classification = classifyOllamaModelInTags(modelId, parsed);
  if (classification === 'invalid') {
    throw new Error('Ollama /api/tags returned invalid payload');
  }

  if (request > supersededTagsRequest) {
    supersededTagsRequest = request;
    tagsCache = { baseUrl: normalizedBaseUrl, fetchedAt, payload: parsed };
  }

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
