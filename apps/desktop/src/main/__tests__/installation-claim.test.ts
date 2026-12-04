import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createInstallationClaimHandler } from '../session/installation-claim.ts';

type Dependencies = Parameters<typeof createInstallationClaimHandler>[0];
const reply = (statusCode: number, body: unknown) => ({
  statusCode,
  headers: {},
  body: JSON.stringify(body),
});
function fixture(overrides: Partial<Dependencies> = {}) {
  const frame = { url: 'puntovivo-app://app/index.html#/login' };
  const sender = { isDestroyed: () => false, mainFrame: frame };
  const window = { isDestroyed: () => false, webContents: sender };
  const event = { sender, senderFrame: frame };
  const calls: unknown[] = [];
  const host: NonNullable<ReturnType<Dependencies['getServerHost']>> = {
    getSetupToken: async () => 'b'.repeat(64),
    inject: async input => {
      calls.push(input);
      return reply(200, [{ result: { data: { created: true } } }]);
    },
  };
  const deps: Dependencies = {
    getMainWindow: () => window,
    getServerHost: () => host,
    isHubClient: false,
    isDev: false,
    webDevServerUrl: 'http://localhost:3000',
    ...overrides,
  };
  return {
    frame,
    sender,
    window,
    event,
    calls,
    host,
    handler: createInstallationClaimHandler(deps),
  };
}

test('dispatches only the fixed tRPC claim, with main-owned token and matched CSRF', async () => {
  const f = fixture();
  assert.deepEqual(await f.handler(f.event, { ownerName: 'Owner', token: 'spoof' }), { ok: true });
  assert.equal(f.calls.length, 1);
  const request = f.calls[0] as {
    url: string;
    payload: { '0': { token: string; ownerName: string } };
    headers: Record<string, string>;
    cookies: Record<string, string>;
  };
  assert.equal(request.url, '/api/trpc/auth.completeSetup?batch=1');
  assert.equal(request.payload['0'].token, 'b'.repeat(64));
  assert.equal(request.payload['0'].ownerName, 'Owner');
  assert.equal(request.headers['x-csrf-token'], request.cookies.puntovivo_csrf);
  assert.match(request.headers['x-csrf-token']!, /^[a-z0-9_-]{43}$/i);
});

test('forwards validated initial recovery codes from auth.completeSetup', async () => {
  const f = fixture();
  const sampleCodes = ['AAAAA-BBBBB-CCCCC-DDDDD', 'EEEEE-FFFFF-GGGGG-HHHHH'];
  f.host.inject = async () =>
    reply(200, [{ result: { data: { created: true, recoveryCodes: sampleCodes } } }]);
  assert.deepEqual(await f.handler(f.event, { ownerName: 'Owner' }), {
    ok: true,
    recoveryCodes: sampleCodes,
  });
});

for (const malformed of [
  ['not-a-code'],
  ['AAAAA-BBBBB-CCCCC-DDDDD', 42],
  'AAAAA-BBBBB-CCCCC-DDDDD',
]) {
  test(`drops malformed recovery codes instead of forwarding ${JSON.stringify(malformed)}`, async () => {
    const f = fixture();
    f.host.inject = async () =>
      reply(200, [{ result: { data: { created: true, recoveryCodes: malformed } } }]);
    assert.deepEqual(await f.handler(f.event, { ownerName: 'Owner' }), { ok: true });
  });
}

for (const mode of [
  'hub',
  'no window',
  'destroyed window',
  'destroyed sender',
  'auxiliary',
  'subframe',
  'navigated',
  'foreign packaged host',
  'packaged auxiliary path',
] as const) {
  test(`denies ${mode} before looking up a server or dispatching`, async () => {
    const f = fixture({
      ...(mode === 'hub' ? { isHubClient: true } : {}),
      ...(mode === 'no window' ? { getMainWindow: () => null } : {}),
      getServerHost: () => {
        throw new Error('must not access server');
      },
    });
    if (mode === 'destroyed window') f.window.isDestroyed = () => true;
    if (mode === 'destroyed sender') f.sender.isDestroyed = () => true;
    if (mode === 'auxiliary') f.event.sender = { ...f.sender };
    if (mode === 'subframe') f.event.senderFrame = { ...f.frame };
    if (mode === 'navigated') f.frame.url = 'https://attacker.example/';
    if (mode === 'foreign packaged host') f.frame.url = 'puntovivo-app://other/index.html';
    if (mode === 'packaged auxiliary path') f.frame.url = 'puntovivo-app://app/customer.html';
    assert.deepEqual(await f.handler(f.event, {}), {
      ok: false,
      errorCode: 'SETUP_LOCAL_ACCESS_REQUIRED',
    });
    assert.equal(f.calls.length, 0);
  });
}

test('development accepts only its configured loopback origin', async () => {
  const f = fixture({ isDev: true });
  f.frame.url = 'http://localhost:3000/login';
  assert.deepEqual(await f.handler(f.event, {}), { ok: true });
  f.frame.url = 'http://localhost:3001/login';
  assert.deepEqual(await f.handler(f.event, {}), {
    ok: false,
    errorCode: 'SETUP_LOCAL_ACCESS_REQUIRED',
  });
});

test('missing server, completed claim and invalid input return safe errors', async () => {
  const f = fixture({ getServerHost: () => null });
  assert.deepEqual(await f.handler(f.event, {}), {
    ok: false,
    errorCode: 'SETUP_ALREADY_COMPLETED',
  });
  const live = fixture();
  for (const invalid of [null, [], 'string'])
    assert.deepEqual(await live.handler(live.event, invalid), {
      ok: false,
      errorCode: 'VALIDATION_ERROR',
    });
  live.host.getSetupToken = async () => null;
  assert.deepEqual(await live.handler(live.event, {}), {
    ok: false,
    errorCode: 'SETUP_ALREADY_COMPLETED',
  });
});

test('catches dispatch and parse failures without leaking native invoke details', async () => {
  const f = fixture();
  f.host.inject = async () => {
    throw new Error('SECRET /Users/owner/database.db');
  };
  assert.deepEqual(await f.handler(f.event, {}), { ok: false, errorCode: 'INTERNAL_SERVER_ERROR' });
  f.host.inject = async () => ({ statusCode: 200, headers: {}, body: 'SECRET {' });
  assert.deepEqual(await f.handler(f.event, {}), { ok: false, errorCode: 'INTERNAL_SERVER_ERROR' });
});

test('forwards only safe setup codes, not HTTP messages or stacks', async () => {
  const f = fixture();
  f.host.inject = async () =>
    reply(429, [{ error: { message: 'SECRET', data: { errorCode: 'SETUP_BUSY' } } }]);
  assert.deepEqual(await f.handler(f.event, {}), { ok: false, errorCode: 'SETUP_BUSY' });
  f.host.inject = async () =>
    reply(500, [{ error: { message: 'SECRET', data: { errorCode: 'SECRET' } } }]);
  assert.deepEqual(await f.handler(f.event, {}), { ok: false, errorCode: 'INTERNAL_SERVER_ERROR' });
});

test('contains structured-clone cyclic input when JSON transport cannot serialize it', async () => {
  const f = fixture();
  f.host.inject = async input => {
    JSON.stringify(input.payload);
    return reply(200, [{ result: { data: { created: true } } }]);
  };
  const cyclic: Record<string, unknown> = {};
  cyclic.self = cyclic;
  assert.deepEqual(await f.handler(f.event, cyclic), {
    ok: false,
    errorCode: 'INTERNAL_SERVER_ERROR',
  });
});

test('contains capability lookup failure during database teardown', async () => {
  const f = fixture();
  f.host.getSetupToken = async () => {
    throw new Error('database connection is closed: private path');
  };
  assert.deepEqual(await f.handler(f.event, {}), { ok: false, errorCode: 'INTERNAL_SERVER_ERROR' });
  assert.equal(f.calls.length, 0);
});
