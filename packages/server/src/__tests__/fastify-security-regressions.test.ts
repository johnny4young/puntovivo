import { execFile } from 'node:child_process';
import { once } from 'node:events';
import { connect, type AddressInfo } from 'node:net';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import Fastify, { type FastifyReply, type FastifyRequest } from 'fastify';
import { describe, expect, it, onTestFinished } from 'vitest';

const CHILD_TIMEOUT_MS = 8000;
// The test budget must outlast the child's own bound so a hang reports the
// child's failure instead of the default 5 s Vitest timeout.
const CHILD_TEST_TIMEOUT_MS = CHILD_TIMEOUT_MS + 2000;

function createApp() {
  const app = Fastify({ logger: false });
  onTestFinished(() => app.close());
  return app;
}

async function expectChildSucceeds(script: string, nodeArgs: string[] = []) {
  // Coverage instrumentation in the child would distort the memory reading.
  const { NODE_V8_COVERAGE: _coverage, ...env } = process.env;
  const result = await promisify(execFile)(
    process.execPath,
    [...nodeArgs, '--input-type=module', '--eval', script],
    {
      cwd: fileURLToPath(new URL('../../', import.meta.url)),
      env,
      timeout: CHILD_TIMEOUT_MS,
      maxBuffer: 64 * 1024,
    }
  );
  expect(result.stderr).toBe('');
  expect(result.stdout).toBe('');
}

// Exercise the installed dependency, not a mock or a version-only assertion.
// These test-only routes are not additions to the application's tRPC API.
describe('Fastify security contracts', () => {
  it.each(['body', 'querystring', 'query', 'params', 'headers'])(
    'enforces a deny-all boolean %s schema',
    async part => {
      const app = createApp();
      let calls = 0;
      app.post('/deny/:id', { schema: { [part]: false } }, async () => {
        calls++;
        return { accepted: true };
      });
      app.post('/allow/:id', { schema: { [part]: true } }, async () => ({ accepted: true }));
      const request = { method: 'POST' as const, payload: { item: 'valid' } };

      const denied = await app.inject({ ...request, url: '/deny/one?item=valid' });
      expect(denied.statusCode).toBe(400);
      expect(calls).toBe(0);
      const allowed = await app.inject({ ...request, url: '/allow/one?item=valid' });
      expect(allowed.statusCode).toBe(200);
      expect(allowed.json()).toEqual({ accepted: true });
    }
  );

  it.each([
    { operation: 'read', value: { operation: 'delete' } },
    { operation: 'read', error: 'payload-is-not-a-validation-result' },
  ])('preserves an async-validated body containing $value or $error', async payload => {
    const app = createApp();
    app.post(
      '/async',
      {
        schema: {
          body: {
            $async: true,
            type: 'object',
            required: ['operation'],
            properties: { operation: { const: 'read' } },
          },
        },
      },
      async request => request.body
    );

    const valid = await app.inject({ method: 'POST', url: '/async', payload });
    expect(valid.statusCode).toBe(200);
    expect(valid.json()).toEqual(payload);
    const invalid = await app.inject({
      method: 'POST',
      url: '/async',
      payload: { operation: 'delete' },
    });
    expect(invalid.statusCode).toBe(400);
  });

  it('preserves the synchronous custom-validator replacement contract', async () => {
    const app = createApp();
    app.setValidatorCompiler(() => () => ({ value: { operation: 'normalized' } }));
    app.post('/sync', { schema: { body: { type: 'object' } } }, async request => request.body);
    const response = await app.inject({
      method: 'POST',
      url: '/sync',
      payload: { operation: 'read' },
    });
    expect(response.statusCode).toBe(200);
    expect(response.json()).toEqual({ operation: 'normalized' });
  });

  it.each([
    { dependencies: { 'X-Action': ['X-Action-Token'] } },
    { allOf: [{ required: ['X-Action-Token'] }] },
  ])('normalizes cross-header and nested schema assertions (%j)', async assertion => {
    const app = createApp();
    let calls = 0;
    app.get(
      '/headers',
      {
        schema: {
          headers: {
            type: 'object',
            properties: { 'X-Action': { type: 'string' }, 'X-Action-Token': { type: 'string' } },
            ...assertion,
          },
        },
      },
      async () => {
        calls++;
        return { accepted: true };
      }
    );
    const denied = await app.inject({ url: '/headers', headers: { 'x-action': 'read' } });
    expect(denied.statusCode).toBe(400);
    expect(calls).toBe(0);
    const allowed = await app.inject({
      url: '/headers',
      headers: { 'x-action': 'read', 'x-action-token': 'test-only-token' },
    });
    expect(allowed.statusCode).toBe(200);
    expect(allowed.json()).toEqual({ accepted: true });
    expect(calls).toBe(1);
  });

  it('rejects malformed URLs before sibling private fallback handlers run', async () => {
    const app = createApp();
    let privateCalls = 0;
    app.register(
      async publicApp => {
        publicApp.get('/known', async () => ({ public: true }));
        publicApp.setNotFoundHandler(async (_request, reply) =>
          reply.code(404).send({ public: true })
        );
      },
      { prefix: '/public' }
    );
    app.register(
      async privateApp => {
        privateApp.get('/known', async () => ({ private: true }));
        privateApp.setNotFoundHandler(
          {
            preHandler: async (request: FastifyRequest, reply: FastifyReply) => {
              if (request.headers.authorization !== 'Bearer test-only-token') {
                return reply.code(401).send({ denied: true });
              }
            },
          },
          (_request, reply) => {
            privateCalls++;
            reply.send({ private: true });
          }
        );
      },
      { prefix: '/private' }
    );

    const malformed = await app.inject({ method: 'DELETE', url: '/public/%c0' });
    expect(malformed.statusCode).toBe(400);
    expect(privateCalls).toBe(0);
    const publicMissing = await app.inject({ url: '/public/missing' });
    expect(publicMissing.statusCode).toBe(404);
    expect(publicMissing.json()).toEqual({ public: true });
    const privateDenied = await app.inject({ url: '/private/missing' });
    expect(privateDenied.statusCode).toBe(401);
    expect(privateCalls).toBe(0);
    const privateAllowed = await app.inject({
      url: '/private/missing',
      headers: { authorization: 'Bearer test-only-token' },
    });
    expect(privateAllowed.statusCode).toBe(200);
    expect(privateAllowed.json()).toEqual({ private: true });
    expect(privateCalls).toBe(1);
  });

  it(
    'serves HTTP/2 trailers without a connection-header crash',
    async () => {
      // An affected version terminates the process. Isolate that failure in a
      // bounded child; inject() cannot exercise Node's HTTP/2 header serializer.
      // Loopback port 0 is test-owned; the application remains HTTP/1 + tRPC.
      const script = `
      import assert from 'node:assert/strict';
      import { connect } from 'node:http2';
      import { once } from 'node:events';
      import Fastify from 'fastify';
      const app = Fastify({ http2: true, logger: false });
      app.get('/trailers', async (_request, reply) => {
        reply.trailer('x-test-proof', async () => 'verified');
        return 'payload';
      });
      app.get('/health', async () => 'alive');
      const address = await app.listen({ host: '127.0.0.1', port: 0 });
      const client = connect(address);
      try {
        const request = client.request({ ':path': '/trailers' });
        let headers, trailers, body = '';
        request.on('response', value => { headers = value; });
        request.on('trailers', value => { trailers = value; });
        request.setEncoding('utf8');
        request.on('data', chunk => { body += chunk; });
        await once(request, 'end');
        assert.equal(headers[':status'], 200);
        assert.equal(headers['transfer-encoding'], undefined);
        assert.equal(trailers['x-test-proof'], 'verified');
        assert.equal(body, 'payload');
        const health = client.request({ ':path': '/health' });
        let healthBody = '';
        health.setEncoding('utf8');
        health.on('data', chunk => { healthBody += chunk; });
        await once(health, 'end');
        assert.equal(healthBody, 'alive');
      } finally {
        client.destroy();
        await app.close();
      }
    `;
      await expectChildSucceeds(script);
    },
    CHILD_TEST_TIMEOUT_MS
  );

  it('no ejecuta el handler si el cliente se desconecta mientras onSend retiene el rechazo', async () => {
    const app = createApp();
    const held = Promise.withResolvers<void>();
    const gate = Promise.withResolvers<void>();
    let calls = 0;
    app.addHook('onRequest', async (_request, reply) => reply.code(401).send({ denied: true }));
    app.addHook('onSend', async () => {
      held.resolve();
      await gate.promise;
    });
    app.post('/protected', async () => {
      calls++;
      return {};
    });
    await app.listen({ host: '127.0.0.1', port: 0 });
    const serverSocket = once(app.server, 'connection').then(([socket]) => once(socket, 'close'));
    const client = connect((app.server.address() as AddressInfo).port, '127.0.0.1');
    try {
      client.write('POST /protected HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n');
      await held.promise;
      client.destroy();
      await serverSocket;
      await sleep(20);
      expect(calls).toBe(0);
    } finally {
      client.destroy();
      gate.resolve();
    }
    await sleep(20);
    expect(calls).toBe(0);
  });

  it('normaliza los nombres canónicos en un esquema de encabezados registrado con $id', async () => {
    const app = createApp();
    app.addSchema({
      $id: 'action-headers',
      type: 'object',
      properties: { 'X-Action': { type: 'string' }, 'X-Action-Token': { type: 'string' } },
      dependencies: { 'X-Action': ['X-Action-Token'] },
    });
    let calls = 0;
    app.get('/headers', { schema: { headers: app.getSchema('action-headers') } }, async () => {
      calls++;
      return { accepted: true };
    });
    const denied = await app.inject({ url: '/headers', headers: { 'x-action': 'read' } });
    expect(denied.statusCode).toBe(400);
    expect(calls).toBe(0);
    const allowed = await app.inject({
      url: '/headers',
      headers: { 'x-action': 'read', 'x-action-token': 'test-only-token' },
    });
    expect(allowed.statusCode).toBe(200);
    expect(calls).toBe(1);
  });

  it(
    'no amplifica la memoria de un cuerpo pendiente en fragmentos de un byte',
    () =>
      expectChildSucceeds(
        `
      import assert from 'node:assert/strict';
      import { PassThrough } from 'node:stream';
      import { setImmediate as tick } from 'node:timers/promises';
      import Fastify from 'fastify';
      const CHUNKS = 100_000;
      const app = Fastify({ logger: false });
      let body;
      app.addHook('preParsing', async (request, _reply, original) => {
        original.resume();
        delete request.headers['content-length'];
        return body;
      });
      app.post('/pending', async request => ({ length: request.body.length }));
      await app.ready();
      const send = async (chunks, whilePending = () => {}) => {
        body = new PassThrough({ highWaterMark: CHUNKS * 2 });
        const response = app.inject({
          method: 'POST', url: '/pending',
          headers: { 'content-type': 'application/json' }, payload: '{}',
        });
        while (body.listenerCount('data') === 0) await tick();
        let received = 0;
        body.on('data', () => { received++; });
        const before = retained();
        for (let i = 0; i < chunks; i++) {
          body.write(Buffer.from([0x20]));
          if (i % 1000 === 0) await tick();
        }
        while (received < chunks) await tick();
        whilePending((retained() - before) / chunks);
        body.end('[1]');
        const result = await response;
        assert.equal(result.statusCode, 200, result.body);
        assert.deepEqual(result.json(), { length: 1 });
      };
      const retained = () => { gc(); gc(); const m = process.memoryUsage(); return m.heapUsed + m.external; };
      await send(1000);
      await send(CHUNKS, perByte => {
        assert.ok(perByte < 40, 'retained ' + perByte.toFixed(1) + ' bytes per body byte');
      });
      await app.close();
    `,
        ['--expose-gc']
      ),
    CHILD_TEST_TIMEOUT_MS
  );

  it(
    'responde 503 sin caerse cuando vence handlerTimeout con un onSend pendiente',
    () =>
      expectChildSucceeds(`
      import assert from 'node:assert/strict';
      import { setTimeout as sleep } from 'node:timers/promises';
      import Fastify from 'fastify';
      const app = Fastify({ logger: false });
      let releaseFirst;
      app.addHook('onSend', (request, _reply, payload, done) => {
        if (request.url === '/slow' && !releaseFirst) releaseFirst = () => done(null, payload);
        else done(null, payload);
      });
      app.get('/slow', { handlerTimeout: 30 }, async () => ({ late: true }));
      app.get('/health', async () => 'alive');
      const base = await app.listen({ host: '127.0.0.1', port: 0 });
      const slow = await fetch(base + '/slow');
      assert.equal(slow.status, 503);
      assert.ok(!(await slow.text()).includes('late'));
      releaseFirst();
      await sleep(20);
      assert.equal(await (await fetch(base + '/health')).text(), 'alive');
      await app.close();
      process.exit(0);
    `),
    CHILD_TEST_TIMEOUT_MS
  );

  it(
    'destruye un stream enviado después de que el cliente reinicia la petición HTTP/2',
    () =>
      expectChildSucceeds(`
      import assert from 'node:assert/strict';
      import { once } from 'node:events';
      import { connect, constants } from 'node:http2';
      import { Readable } from 'node:stream';
      import Fastify from 'fastify';
      const app = Fastify({ http2: true, logger: false });
      const entered = Promise.withResolvers();
      const payload = new Readable({ read() {} });
      app.get('/stream', async (request, reply) => {
        const reset = once(request.raw.stream, 'close');
        entered.resolve();
        await reset;
        return reply.send(payload);
      });
      const client = connect(await app.listen({ host: '127.0.0.1', port: 0 }));
      client.on('error', () => {});
      const request = client.request({ ':path': '/stream' });
      request.on('error', () => {});
      await entered.promise;
      request.close(constants.NGHTTP2_CANCEL);
      if (!payload.destroyed) {
        await once(payload, 'close', { signal: AbortSignal.timeout(3000) }).catch(() => {});
      }
      assert.equal(payload.destroyed, true);
      client.destroy();
      await app.close();
      process.exit(0);
    `),
    CHILD_TEST_TIMEOUT_MS
  );
});
