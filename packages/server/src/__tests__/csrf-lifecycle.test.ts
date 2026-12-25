import { setTimeout as sleep } from 'node:timers/promises';
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { createServer, type PuntovivoServer } from '../index.js';
import { CSRF_COOKIE_NAME, CSRF_HEADER_NAME } from '../security/csrf.js';
import { REFRESH_COOKIE_NAME } from '../security/authTokens.js';

const PROTECTED_URL = '/api/test-only/protected';
const HOLD_MS = 20;

let server: PuntovivoServer;
let handlerCalls = 0;

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
  // The app has no async onSend hook of its own; this one keeps the response
  // unsent after the CSRF hook settles.
  server.app.addHook('onSend', async () => {
    await sleep(HOLD_MS);
  });
  server.app.post(PROTECTED_URL, async () => {
    handlerCalls++;
    return { accepted: true };
  });
});

afterAll(async () => {
  await server?.close();
});

beforeEach(() => {
  handlerCalls = 0;
});

describe('ciclo de vida tras un rechazo CSRF con un onSend asíncrono pendiente', () => {
  it.each([
    {
      name: 'cookie de refresh inválida con Authorization',
      headers: { authorization: 'Bearer invalid' },
    },
    { name: 'cookie de refresh inválida sin encabezado CSRF', headers: {} },
  ])('no ejecuta el handler: $name', async ({ headers }) => {
    const response = await server.app.inject({
      method: 'POST',
      url: PROTECTED_URL,
      headers,
      cookies: { [REFRESH_COOKIE_NAME]: 'invalid' },
    });
    await sleep(HOLD_MS);

    expect(response.statusCode).toBe(403);
    expect(response.json().error).toMatchObject({
      message: expect.stringContaining('CSRF_VALIDATION_FAILED'),
      code: -32003,
    });
    expect(handlerCalls).toBe(0);
  });

  it('ejecuta el handler una vez cuando el par CSRF es válido', async () => {
    const token = 'a'.repeat(43);
    const response = await server.app.inject({
      method: 'POST',
      url: PROTECTED_URL,
      headers: { [CSRF_HEADER_NAME]: token },
      cookies: { [REFRESH_COOKIE_NAME]: 'invalid', [CSRF_COOKIE_NAME]: token },
    });

    expect(response.statusCode).toBe(200);
    expect(handlerCalls).toBe(1);
  });
});
