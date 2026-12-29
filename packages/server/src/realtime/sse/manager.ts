import { createModuleLogger } from '../../logging/logger.js';
import {
  SSE_CLIENT_QUEUE_LIMIT_BYTES,
  SSE_REPLAY_GAP_EVENT,
  SSE_REPLAY_LIMIT,
  type SseAudience,
  type SseClient,
  type SseEvent,
  type SseReplayResult,
} from './contracts.js';
import { formatSseMessage, parseEventId } from './protocol.js';

const sseLog = createModuleLogger('sse');

const LOOPBACK_HOSTS = new Set(['127.0.0.1', 'localhost', '::1', '[::1]']);

function resolveLoopbackPublishTarget(): { url: string; token: string } | null {
  const rawUrl = process.env.PUNTOVIVO_SSE_PUBLISH_URL?.trim();
  const token = process.env.PUNTOVIVO_INTERNAL_PUBLISH_TOKEN?.trim();
  if (!rawUrl || !token) return null;
  try {
    const parsed = new URL(rawUrl);
    if (parsed.protocol !== 'http:' || !LOOPBACK_HOSTS.has(parsed.hostname)) {
      return null;
    }
    return { url: parsed.toString(), token };
  } catch {
    return null;
  }
}

interface BufferedSseEvent {
  id: string;
  collection: string;
  siteId?: string | null | undefined;
  message: string;
}

interface SseClientState {
  client: SseClient;
  pendingMessages: string[];
  pendingBytes: number;
  waitingForDrain: boolean;
  drainListener: (() => void) | null;
}

/**
 * SSE Manager - Handles client connections and broadcasts
 */
export class SseManager {
  private clients: Map<string, SseClientState> = new Map();
  private eventIdsByTenant: Map<string, number> = new Map();
  private replayByTenant: Map<string, BufferedSseEvent[]> = new Map();
  private bridgeTail: Promise<void> = Promise.resolve();
  private bridgeQueued = 0;
  private bridgeFailing = false;

  /**
   * Add a new client connection
   */
  addClient(client: SseClient): void {
    this.clients.set(client.id, {
      client,
      pendingMessages: [],
      pendingBytes: 0,
      waitingForDrain: false,
      drainListener: null,
    });
    sseLog.debug({ clientId: client.id, totalClients: this.clients.size }, 'client connected');
  }

  /**
   * Remove a client connection
   */
  removeClient(clientId: string): void {
    const state = this.clients.get(clientId);
    if (state?.drainListener && typeof state.client.reply.raw.off === 'function') {
      state.client.reply.raw.off('drain', state.drainListener);
    }
    this.clients.delete(clientId);
    sseLog.debug({ clientId, totalClients: this.clients.size }, 'client disconnected');
  }

  /**
   * Get all connected clients
   */
  getClients(): SseClient[] {
    return Array.from(this.clients.values(), state => state.client);
  }

  /**
   * Connected clients, optionally narrowed to one tenant.
   *
   * The diagnostic endpoint asks per tenant: a global figure tells one
   * shop how busy every other shop on the install is, which is tenant
   * information even though it is only a number.
   */
  getClientCount(tenantId?: string): number {
    if (tenantId === undefined) {
      return this.clients.size;
    }
    let count = 0;
    for (const state of this.clients.values()) {
      if (state.client.tenantId === tenantId) count++;
    }
    return count;
  }

  /**
   * Broadcast an event to all subscribed clients
   *
   * @param eventName - Event name (e.g., 'products.create', 'sales.update')
   * @param data - Event data to send
   * @param tenantId - Tenant ID that owns the event and its replay history
   * @param audience - Site the event belongs to; confined terminals of other sites skip it.
   *   Kept out of `data` so the payload never discloses site topology.
   */
  broadcast(eventName: string, data: unknown, tenantId: string, audience: SseAudience = {}): void {
    // String.prototype.split always returns a non-empty array (even an
    // empty input yields ['']), so the first element is guaranteed to
    // be a string. The `?? eventName` is a no-op defensive fallback that
    // satisfies `noUncheckedIndexedAccess` without an assertion.
    const collection = eventName.split('.')[0] ?? eventName;
    const eventId = (this.eventIdsByTenant.get(tenantId) ?? 0) + 1;
    this.eventIdsByTenant.set(tenantId, eventId);
    const event: SseEvent = {
      event: eventName,
      data,
      id: String(eventId),
    };
    const message = formatSseMessage(event);
    const eventSiteId = audience.siteId ?? null;
    this.appendReplayEvent(tenantId, {
      id: event.id ?? String(eventId),
      collection,
      siteId: eventSiteId,
      message,
    });

    let sentCount = 0;

    for (const state of this.clients.values()) {
      const { client } = state;
      if (client.tenantId !== tenantId) {
        continue;
      }

      if (client.pairedSiteId && eventSiteId && eventSiteId !== client.pairedSiteId) {
        continue;
      }

      // Filter by collection subscription
      if (!this.clientAccepts(client, collection)) {
        continue;
      }

      if (this.writeToClient(state, message)) {
        sentCount++;
      }
    }

    if (sentCount > 0) {
      sseLog.debug({ eventName, sentCount }, 'broadcast delivered');
    }

    // Opt-in Strangler Fig bridge: serialize loopback mirrors so sequential
    // Fastify broadcasts preserve replay order without blocking mutations.
    const bridge = resolveLoopbackPublishTarget();
    if (bridge && this.bridgeQueued >= SSE_REPLAY_LIMIT) {
      this.reportBridgeDrop(eventName, 'queue full');
    } else if (bridge) {
      const payload = JSON.stringify({
        eventName,
        data,
        tenantId,
        audience: { siteId: eventSiteId },
      });
      this.bridgeQueued += 1;
      this.bridgeTail = this.bridgeTail
        .then(async () => {
          try {
            const response = await fetch(bridge.url, {
              method: 'POST',
              headers: {
                'content-type': 'application/json',
                'x-puntovivo-internal-token': bridge.token,
              },
              body: payload,
              signal: AbortSignal.timeout(1500),
            });
            // Unread bodies keep their socket busy.
            await response.body?.cancel();
            if (!response.ok) throw new Error(`HTTP ${response.status}`);
            this.bridgeFailing = false;
          } catch (err: unknown) {
            this.reportBridgeDrop(eventName, err instanceof Error ? err.message : String(err));
          } finally {
            this.bridgeQueued = Math.max(0, this.bridgeQueued - 1);
          }
        })
        .catch(() => {
          this.bridgeQueued = Math.max(0, this.bridgeQueued - 1);
        });
    }
  }

  /** Warns once per outage, so a stopped front door cannot flood the log. */
  private reportBridgeDrop(eventName: string, reason: string): void {
    const level = this.bridgeFailing ? 'debug' : 'warn';
    this.bridgeFailing = true;
    sseLog[level]({ eventName, reason }, 'realtime event not forwarded to the front door');
  }

  /**
   * Send an event to a specific client
   */
  sendTo(clientId: string, event: SseEvent): boolean {
    const state = this.clients.get(clientId);
    return state ? this.writeToClient(state, formatSseMessage(event)) : false;
  }

  /** Replay buffered tenant events newer than the reconnect cursor. */
  replayTo(clientId: string, lastEventId: string | null): SseReplayResult {
    const state = this.clients.get(clientId);
    if (!state || !lastEventId) return { replayed: 0, gap: false };

    const cursor = parseEventId(lastEventId);
    const history = state.client.tenantId
      ? (this.replayByTenant.get(state.client.tenantId) ?? [])
      : [];
    const gapReason = this.resolveReplayGap(cursor, history);
    if (gapReason) {
      const oldestAvailableId = history[0]?.id ?? null;
      const latestAvailableId = history.at(-1)?.id ?? null;
      this.sendTo(clientId, {
        event: SSE_REPLAY_GAP_EVENT,
        data: {
          reason: gapReason,
          requestedId: lastEventId,
          oldestAvailableId,
          latestAvailableId,
        },
      });
    }

    if (cursor === null) {
      return { replayed: 0, gap: true, reason: 'cursor-invalid' };
    }

    let replayed = 0;
    for (const event of history) {
      if (Number(event.id) <= cursor || !this.clientAccepts(state.client, event.collection)) {
        continue;
      }
      if (state.client.pairedSiteId && event.siteId && event.siteId !== state.client.pairedSiteId) {
        continue;
      }
      if (!this.writeToClient(state, event.message)) break;
      replayed += 1;
    }

    return gapReason ? { replayed, gap: true, reason: gapReason } : { replayed, gap: false };
  }

  private appendReplayEvent(tenantId: string, event: BufferedSseEvent): void {
    const history = this.replayByTenant.get(tenantId) ?? [];
    history.push(event);
    if (history.length > SSE_REPLAY_LIMIT) {
      history.splice(0, history.length - SSE_REPLAY_LIMIT);
    }
    this.replayByTenant.set(tenantId, history);
  }

  private resolveReplayGap(
    cursor: number | null,
    history: readonly BufferedSseEvent[]
  ): SseReplayResult['reason'] | undefined {
    if (cursor === null) return 'cursor-invalid';
    if (history.length === 0) return cursor > 0 ? 'history-unavailable' : undefined;

    const oldest = Number(history[0]?.id);
    const latest = Number(history.at(-1)?.id);
    if (cursor > latest) return 'cursor-ahead';
    if (cursor < oldest - 1) return 'history-evicted';
    return undefined;
  }

  /**
   * A client hears a collection only when it subscribed to it.
   *
   * An empty list means NOTHING, not everything. The inverse used to hold,
   * which turned a subscription with no `collections` parameter into a
   * tenant-wide firehose for any authenticated role. The endpoint now
   * resolves an explicit authorized set before the client is added, and
   * this fails closed for anything that builds a client another way.
   *
   * There is deliberately no wildcard entry: the subscribe route cannot
   * produce one (its query pattern rejects the character and the authorizer
   * only ever returns named collections), so leaving the branch in would be
   * an unreachable bypass waiting for a caller.
   */
  private clientAccepts(client: SseClient, collection: string): boolean {
    return client.collections.includes(collection);
  }

  private writeToClient(state: SseClientState, message: string): boolean {
    if (!this.clients.has(state.client.id)) return false;
    if (state.waitingForDrain) return this.queueMessage(state, message);

    try {
      const writable = state.client.reply.raw.write(message);
      if (!writable) this.waitForDrain(state);
      return true;
    } catch {
      this.removeClient(state.client.id);
      return false;
    }
  }

  private queueMessage(state: SseClientState, message: string): boolean {
    const messageBytes = Buffer.byteLength(message);
    if (state.pendingBytes + messageBytes > SSE_CLIENT_QUEUE_LIMIT_BYTES) {
      sseLog.warn(
        { clientId: state.client.id, pendingBytes: state.pendingBytes },
        'disconnecting slow SSE client'
      );
      try {
        state.client.reply.raw.end();
      } catch {
        // The connection may already be gone; removal is still required.
      }
      this.removeClient(state.client.id);
      return false;
    }

    state.pendingMessages.push(message);
    state.pendingBytes += messageBytes;
    return true;
  }

  private waitForDrain(state: SseClientState): void {
    if (state.waitingForDrain) return;
    state.waitingForDrain = true;
    const listener = () => {
      state.drainListener = null;
      if (this.clients.get(state.client.id) !== state) return;
      state.waitingForDrain = false;
      this.flushPending(state);
    };
    state.drainListener = listener;
    state.client.reply.raw.once('drain', listener);
  }

  private flushPending(state: SseClientState): void {
    while (!state.waitingForDrain && state.pendingMessages.length > 0) {
      const message = state.pendingMessages.shift();
      if (!message) continue;
      state.pendingBytes -= Buffer.byteLength(message);
      if (!this.writeToClient(state, message)) return;
    }
  }
}
