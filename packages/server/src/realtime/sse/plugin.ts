import type { FastifyPluginCallback, FastifyRequest } from 'fastify';
import fp from 'fastify-plugin';

import type { UserRole } from '@puntovivo/shared/roles';

import { verifyAccessToken } from '../../security/authTokens.js';
import {
  firstHeaderValue,
  resolveDeviceSiteConfinement,
} from '../../services/devices/siteConfinement.js';
import {
  isRealtimeSubscriptionStillAuthorized,
  resolveRealtimeSubscription,
} from './authorization.js';
import type { SseClient } from './contracts.js';
import { SseManager } from './manager.js';
import { generateClientId, getCorsHeaders, resolveLastEventId } from './protocol.js';

interface SsePluginOptions {
  corsOrigins?: string[];
}

export interface RealtimeIdentity {
  tenantId: string;
  role: UserRole;
  pairedSiteId?: string | null | undefined;
  pairedSiteMismatch?: boolean | undefined;
}

export async function resolveRealtimeIdentity(
  request: FastifyRequest
): Promise<RealtimeIdentity | null> {
  const payload = await verifyAccessToken(request);
  if (!payload?.tenantId || !payload.role) {
    return null;
  }
  const db = (request.server as { db?: typeof request.server.db } | undefined)?.db;
  const siteHeader = firstHeaderValue(request.headers['x-site-id']);
  const confinement = db
    ? await resolveDeviceSiteConfinement(db, {
        tenantId: payload.tenantId,
        familyId: payload.familyId,
        deviceId: firstHeaderValue(request.headers['x-device-id']),
      })
    : null;
  const pairedSiteId = confinement?.pairedSiteId ?? null;
  let pairedSiteMismatch = confinement?.deviceHeaderMismatch ?? false;
  if (pairedSiteId && siteHeader && siteHeader !== pairedSiteId) {
    pairedSiteMismatch = true;
  }
  return { tenantId: payload.tenantId, role: payload.role, pairedSiteId, pairedSiteMismatch };
}

/** Resolve the tenant from the canonical access session on every stream check. */
export async function resolveRealtimeTenantId(request: FastifyRequest): Promise<string | null> {
  const identity = await resolveRealtimeIdentity(request);
  return identity?.tenantId ?? null;
}

/**
 * Fastify plugin for SSE support
 */
const ssePluginCallback: FastifyPluginCallback<SsePluginOptions> = (fastify, opts, done) => {
  const manager = new SseManager();
  const allowedOrigins = opts.corsOrigins ?? [];

  // Decorate fastify instance with SSE manager
  fastify.decorate('sse', manager);

  // Close waits for open responses, and a stream never ends on its own, so a
  // single subscriber would otherwise hold every stop, backup and restore.
  const openStreams = new Set<() => void>();
  let closing = false;
  fastify.addHook('preClose', done => {
    closing = true;
    for (const end of openStreams) end();
    done();
  });

  // SSE subscribe endpoint
  fastify.get<{
    Querystring: { collections?: string; lastEventId?: string };
  }>('/api/realtime/subscribe', {
    schema: {
      querystring: {
        type: 'object',
        properties: {
          collections: {
            type: 'string',
            maxLength: 256,
            pattern: '^[a-z][a-z0-9_-]*(,[a-z][a-z0-9_-]*)*$',
          },
          lastEventId: { type: 'string', maxLength: 20, pattern: '^\\d+$' },
        },
      },
    },
    handler: async (request, reply) => {
      const clientId = generateClientId();
      const requested = request.query.collections?.split(',').map(c => c.trim()) || [];
      const identity = await resolveRealtimeIdentity(request);
      const corsHeaders = getCorsHeaders(request.headers.origin, allowedOrigins);

      if (!identity) {
        return reply
          .code(401)
          .headers(corsHeaders)
          .send({ error: 'Realtime subscription requires authentication' });
      }

      const { tenantId, role, pairedSiteId, pairedSiteMismatch } = identity;
      if (pairedSiteMismatch) {
        return reply
          .code(403)
          .headers(corsHeaders)
          .send({ error: 'This terminal is paired to a different site' });
      }
      // Authorize BEFORE any stream header is written: a rejected
      // subscription must look like an ordinary JSON error, not a stream
      // that opens and then dies.
      const collections = await resolveRealtimeSubscription({
        db: fastify.db,
        tenantId,
        role,
        requested,
      });

      if (collections.length === 0) {
        return reply
          .code(403)
          .headers(corsHeaders)
          .send({ error: 'Realtime subscription is not authorized for this role' });
      }

      // Close or the peer may have gone while the checks above awaited.
      if (closing || request.raw.destroyed) {
        return reply
          .code(503)
          .headers({ ...corsHeaders, connection: 'close' })
          .send({ error: 'Realtime is unavailable' });
      }

      // Set SSE headers
      reply.raw.writeHead(200, {
        'Content-Type': 'text/event-stream',
        'Cache-Control': 'no-cache',
        Connection: 'keep-alive',
        'X-Accel-Buffering': 'no', // Disable nginx buffering
        ...corsHeaders,
      });

      // Add the client before writes so connected/replay traffic shares the
      // same backpressure path as ordinary broadcasts.
      const client: SseClient = {
        id: clientId,
        reply,
        collections,
        tenantId,
        pairedSiteId: pairedSiteId ?? null,
        connectedAt: new Date(),
      };
      manager.addClient(client);

      manager.sendTo(clientId, {
        event: 'connected',
        data: {
          clientId,
          collections,
          timestamp: new Date().toISOString(),
        },
      });
      const lastEventId = resolveLastEventId(
        request.headers['last-event-id'],
        request.query.lastEventId
      );
      manager.replayTo(clientId, lastEventId);

      let heartbeatInterval: ReturnType<typeof setInterval> | null = null;
      let authCheckInFlight = false;

      const cleanupConnection = () => {
        if (heartbeatInterval) {
          clearInterval(heartbeatInterval);
          heartbeatInterval = null;
        }
        openStreams.delete(endConnection);
        manager.removeClient(clientId);
      };
      const endConnection = () => {
        cleanupConnection();
        try {
          reply.raw.end();
        } catch {
          // The peer may already have closed while auth was being checked.
        }
      };

      // Re-verify the same Bearer session before every heartbeat. Access-token
      // expiry, logout, device revocation, user deactivation, or tenant
      // deactivation all close the stream; the client reconnect path then uses
      // the canonical refresh flow or routes back to login.
      heartbeatInterval = setInterval(() => {
        if (authCheckInFlight) return;
        authCheckInFlight = true;
        void resolveRealtimeIdentity(request)
          .then(async activeIdentity => {
            if (
              !activeIdentity ||
              activeIdentity.tenantId !== tenantId ||
              activeIdentity.role !== role ||
              (activeIdentity.pairedSiteId ?? null) !== (pairedSiteId ?? null)
            ) {
              endConnection();
              return;
            }
            if (
              !(await isRealtimeSubscriptionStillAuthorized({
                db: fastify.db,
                tenantId,
                role,
                granted: collections,
              }))
            ) {
              endConnection();
              return;
            }
            if (
              !manager.sendTo(clientId, {
                event: 'heartbeat',
                data: { timestamp: new Date().toISOString() },
              })
            ) {
              cleanupConnection();
            }
          })
          .catch(() => {
            endConnection();
          })
          .finally(() => {
            authCheckInFlight = false;
          });
      }, 30000);

      openStreams.add(endConnection);
      // Handle client disconnect
      request.raw.on('close', cleanupConnection);

      // Keep connection open (don't call reply.send())
      // The response is managed manually via reply.raw
    },
  });

  // SSE status endpoint. Authenticated and tenant-scoped: it answers
  // "is my shop's stream connected?", never "how busy is this install?".
  fastify.get('/api/realtime/status', async (request, reply) => {
    const identity = await resolveRealtimeIdentity(request);
    if (!identity) {
      return reply.code(401).send({ error: 'Realtime status requires authentication' });
    }
    return {
      clients: manager.getClientCount(identity.tenantId),
      timestamp: new Date().toISOString(),
    };
  });

  done();
};

export const ssePlugin = fp(ssePluginCallback, {
  name: 'sse',
  fastify: '5.x',
});

// Type augmentation for Fastify
declare module 'fastify' {
  interface FastifyInstance {
    sse: SseManager;
  }
}
