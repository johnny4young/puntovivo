/**
 * Hard deadline of one dispatched AI provider call. The HTTP socket timeout in
 * `server/constants.ts` is derived from it: a socket that closes first would
 * drop the answer while the provider call keeps running and is still billed.
 *
 * @module services/ai/deadline
 */
export const AI_CALL_DEADLINE_MS = 60_000;

/** Embeddings feed interactive product search, so they fail fast. */
export const AI_EMBEDDING_DEADLINE_MS = 10_000;
/** A batch re-embeds many products in one request. */
export const AI_EMBEDDING_BATCH_DEADLINE_MS = 30_000;
