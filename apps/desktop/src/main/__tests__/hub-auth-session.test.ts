import { afterEach, describe, it } from 'node:test';
import { strict as assert } from 'node:assert';
import { randomUUID } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createServer } from '@puntovivo/server';
import {
  captureHubAuthIpc,
  createHubAuthSession,
  HUB_AUTH_LOCAL_FAILURE_CODE,
  HUB_AUTH_STATE_FILE,
  normalizeHubAuthUrl,
  type HubRealtimeMessage,
} from '../session/hub-auth-session.ts';
import { createSafeStorageStub, sealForTest, unsealForTest } from './helpers/safe-storage.ts';

const tempDirs: string[] = [];

afterEach(() => {
  for (const path of tempDirs.splice(0)) rmSync(path, { recursive: true, force: true });
});

function tempStatePath(): string {
  const dir = mkdtempSync(join(tmpdir(), 'puntovivo-hub-auth-'));
  tempDirs.push(dir);
  return join(dir, HUB_AUTH_STATE_FILE);
}

const safeStorage = createSafeStorageStub({ getSelectedStorageBackend: () => 'gnome_libsecret' });

function accessToken(sessionVersion: number): string {
  return `header.${Buffer.from(
    JSON.stringify({
      userId: 'user-1',
      tenantId: 'tenant-1',
      email: 'admin@example.test',
      role: 'admin',
      sessionVersion,
    })
  ).toString('base64url')}.signature`;
}

function successResponse(data: unknown, cookies?: { refresh?: string; csrf?: string }): Response {
  const headers = new Headers({ 'content-type': 'application/json' });
  if (cookies?.refresh)
    headers.append('set-cookie', `puntovivo_refresh=${cookies.refresh}; Path=/; HttpOnly`);
  if (cookies?.csrf) headers.append('set-cookie', `puntovivo_csrf=${cookies.csrf}; Path=/`);
  return new Response(JSON.stringify([{ result: { data } }]), { status: 200, headers });
}

/** Narrow fixture access to the server-owned JWT decorator; no desktop runtime dependency. */
interface TestJwtSigner {
  decode(token: string): Record<string, unknown> | null;
  sign(payload: Record<string, unknown>, options: { expiresIn: string }): string;
}

function unauthorizedResponse(): Response {
  return new Response(
    JSON.stringify([
      {
        error: {
          json: {
            message: 'Refresh session is invalid or missing',
            data: {
              code: 'UNAUTHORIZED',
              errorCode: 'AUTH_REFRESH_INVALID',
              httpStatus: 401,
            },
          },
        },
      },
    ]),
    { status: 401, headers: { 'content-type': 'application/json' } }
  );
}

describe('Store Hub main-process auth custody', () => {
  it('requires HTTPS when packaged, including a loopback Hub URL', () => {
    assert.equal(normalizeHubAuthUrl('https://hub.example.test/'), 'https://hub.example.test');
    assert.equal(normalizeHubAuthUrl('http://127.0.0.1:8090/', true), 'http://127.0.0.1:8090');
    assert.throws(() => normalizeHubAuthUrl('http://127.0.0.1:8090/', false), /must use HTTPS/);
    assert.throws(() => normalizeHubAuthUrl('http://192.168.1.8:8090', true), /must use HTTPS/);
    assert.throws(() => normalizeHubAuthUrl('https://user:pass@hub.example.test'), /credentials/);
  });

  it('seals cookies, restores them after restart, and rotates through one main-process refresh', async () => {
    const statePath = tempStatePath();
    const loginToken = accessToken(4);
    const refreshToken = accessToken(5);
    const requests: Array<{ url: string; init?: RequestInit }> = [];
    const responses = [
      successResponse(
        {
          token: loginToken,
          user: {
            id: 'user-1',
            email: 'admin@example.test',
            role: 'admin',
            tenantId: 'tenant-1',
          },
        },
        { refresh: 'refresh-one', csrf: 'csrf-one' }
      ),
      successResponse({ token: refreshToken }, { refresh: 'refresh-two' }),
    ];
    const fetchImpl = (async (input: string | URL | Request, init?: RequestInit) => {
      requests.push({ url: String(input), ...(init ? { init } : {}) });
      const response = responses.shift();
      assert.ok(response);
      return response;
    }) as typeof fetch;

    const first = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      fetchImpl,
    });
    assert.equal(
      (await first.login({ email: 'admin@example.test', password: 'secret' })).token,
      loginToken
    );
    assert.equal((await first.verifyAccessToken(loginToken))?.tenantId, 'tenant-1');
    assert.equal(await first.verifyAccessToken('renderer-forged-token'), null);
    assert.equal(existsSync(statePath), true);
    assert.equal(readFileSync(statePath, 'utf8').includes('refresh-one'), false);
    if (process.platform !== 'win32') assert.equal(statSync(statePath).mode & 0o777, 0o600);

    const restarted = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      fetchImpl,
    });
    assert.equal((await restarted.refresh()).token, refreshToken);
    assert.equal((await restarted.verifyAccessToken(refreshToken))?.sessionVersion, 5);
    const refreshHeaders = new Headers(requests[1]?.init?.headers);
    assert.equal(
      refreshHeaders.get('cookie'),
      'puntovivo_refresh=refresh-one; puntovivo_csrf=csrf-one'
    );
    assert.equal(refreshHeaders.get('x-csrf-token'), 'csrf-one');
    assert.equal(readFileSync(statePath, 'utf8').includes('refresh-two'), false);
  });

  function loginResponse(version: number) {
    return successResponse(
      {
        token: accessToken(version),
        user: { id: 'user-1', email: 'admin@example.test', role: 'admin', tenantId: 'tenant-1' },
      },
      { refresh: `refresh-${version}`, csrf: `csrf-${version}` }
    );
  }

  for (const status of [200, 401]) {
    it(`cannot resurrect or delete Hub custody with a late refresh ${status}`, async () => {
      const statePath = tempStatePath();
      const deferred = createDeferred<Response>();
      const started = createDeferred<void>();
      let logins = 0;
      const auth = createHubAuthSession({
        hubUrl: 'https://hub.example.test',
        getStatePath: () => statePath,
        safeStorage,
        fetchImpl: (async input => {
          if (String(input).includes('auth.login')) return loginResponse(++logins);
          started.resolve();
          return deferred.promise;
        }) as typeof fetch,
      });
      await auth.login({ email: 'admin@example.test', password: 'secret' });
      const pending = auth.refresh();
      const rejected = assert.rejects(pending, /active session changed/);
      await started.promise;
      auth.clear();
      assert.equal(existsSync(statePath), false);
      if (status === 401) await auth.login({ email: 'admin@example.test', password: 'new-secret' });
      deferred.resolve(
        status === 401
          ? unauthorizedResponse()
          : successResponse({ token: accessToken(99) }, { refresh: 'stale-cookie' })
      );
      await rejected;
      assert.equal(await auth.verifyAccessToken(accessToken(99)), null);
      if (status === 200) {
        assert.equal(existsSync(statePath), false);
        assert.equal(await auth.verifyAccessToken(accessToken(1)), null);
      } else {
        assert.equal((await auth.verifyAccessToken(accessToken(2)))?.sessionVersion, 2);
        assert.match(unsealForTest(readFileSync(statePath)), /refresh-2/);
      }
    });
  }

  it('drops in-memory custody even when deleting sealed credentials fails', async () => {
    const statePath = tempStatePath();
    let unreadablePath = false;
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => {
        if (unreadablePath) throw new Error('synthetic filesystem failure');
        return statePath;
      },
      safeStorage,
      fetchImpl: (async () => loginResponse(1)) as typeof fetch,
    });
    await auth.login({ email: 'admin@example.test', password: 'secret' });
    unreadablePath = true;
    assert.throws(() => auth.clear(), /synthetic filesystem failure/);
    assert.equal(await auth.verifyAccessToken(accessToken(1)), null);
    assert.equal(existsSync(statePath), true);
  });

  it('does not let old refresh cleanup remove the new single flight', async () => {
    const statePath = tempStatePath();
    const old = createDeferred<Response>();
    const current = createDeferred<Response>();
    const started = [createDeferred<void>(), createDeferred<void>()];
    let logins = 0;
    let refreshes = 0;
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      fetchImpl: (async input => {
        if (String(input).includes('auth.login')) return loginResponse(++logins);
        const index = refreshes++;
        started[index]?.resolve();
        return index === 0 ? old.promise : current.promise;
      }) as typeof fetch,
    });
    await auth.login({ email: 'admin@example.test', password: 'secret' });
    const before = auth.refresh();
    const rejected = assert.rejects(before, /active session changed/);
    await started[0]!.promise;
    auth.clear();
    await auth.login({ email: 'admin@example.test', password: 'new-secret' });
    const first = auth.refresh();
    await started[1]!.promise;
    old.resolve(unauthorizedResponse());
    await rejected;
    const second = auth.refresh();
    current.resolve(successResponse({ token: accessToken(3) }, { refresh: 'refresh-3' }));
    assert.equal((await first).token, accessToken(3));
    assert.equal((await second).token, accessToken(3));
    assert.equal(refreshes, 2);
  });

  for (const operation of ['login', 'switchStaff', 'logout'] as const) {
    it(`does not commit a pending ${operation} after clear and a new login`, async () => {
      const statePath = tempStatePath();
      const pendingResponse = createDeferred<Response>();
      const started = createDeferred<void>();
      let blockNext = false;
      const auth = createHubAuthSession({
        hubUrl: 'https://hub.example.test',
        getStatePath: () => statePath,
        safeStorage,
        fetchImpl: (async () => {
          if (blockNext) {
            blockNext = false;
            started.resolve();
            return pendingResponse.promise;
          }
          return loginResponse(2);
        }) as typeof fetch,
      });
      await auth.login({ email: 'admin@example.test', password: 'secret' });
      blockNext = true;
      const pending =
        operation === 'login'
          ? auth.login({ email: 'old@example.test', password: 'secret' })
          : operation === 'switchStaff'
            ? auth.switchStaff({ targetUserId: 'old', pin: '123456' })
            : auth.logout();
      const rejected = assert.rejects(pending, /active session changed/);
      await started.promise;
      auth.clear();
      await auth.login({ email: 'new@example.test', password: 'secret' });
      pendingResponse.resolve(loginResponse(99));
      await rejected;
      assert.equal((await auth.verifyAccessToken(accessToken(2)))?.sessionVersion, 2);
      assert.equal(await auth.verifyAccessToken(accessToken(99)), null);
      assert.match(unsealForTest(readFileSync(statePath)), /refresh-2/);
    });
  }

  function csrfRejection() {
    return new Response(
      JSON.stringify({
        error: { message: 'CSRF_VALIDATION_FAILED: missing or invalid CSRF token' },
      }),
      { status: 403 }
    );
  }

  for (const failure of ['rejected-again', 'unavailable', 'unsigned-proof'] as const) {
    it(`bounds CSRF recovery and handles ${failure} without ambiguous rotation retries`, async () => {
      const statePath = tempStatePath();
      let refreshes = 0;
      let bootstraps = 0;
      const auth = createHubAuthSession({
        hubUrl: 'https://hub.example.test',
        getStatePath: () => statePath,
        safeStorage,
        fetchImpl: (async (input, init) => {
          if (String(input).includes('auth.login')) return loginResponse(1);
          if (String(input).includes('health.check')) {
            bootstraps++;
            assert.equal(init?.redirect, 'error');
            assert.equal(new Headers(init?.headers).has('authorization'), false);
            if (failure === 'unavailable') return new Response('{}', { status: 503 });
            return successResponse(
              {},
              {
                csrf: failure === 'unsigned-proof' ? 'x'.repeat(43) : `v1.${'x'.repeat(43)}`,
              }
            );
          }
          refreshes++;
          return csrfRejection();
        }) as typeof fetch,
      });
      await auth.login({ email: 'admin@example.test', password: 'secret' });
      await assert.rejects(auth.refresh());
      assert.equal(bootstraps, 1);
      assert.equal(refreshes, failure === 'rejected-again' ? 2 : 1);
      assert.equal(existsSync(statePath), failure === 'unavailable');
    });
  }

  it('does not rotate or overwrite a new identity after a late CSRF bootstrap', async () => {
    const statePath = tempStatePath();
    const pendingBootstrap = createDeferred<Response>();
    const started = createDeferred<void>();
    let logins = 0;
    let refreshes = 0;
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      fetchImpl: (async input => {
        if (String(input).includes('auth.login')) return loginResponse(++logins);
        if (String(input).includes('health.check')) {
          started.resolve();
          return pendingBootstrap.promise;
        }
        refreshes++;
        return csrfRejection();
      }) as typeof fetch,
    });
    await auth.login({ email: 'admin@example.test', password: 'secret' });
    const pending = auth.refresh();
    const rejected = assert.rejects(pending, /active session changed/);
    await started.promise;
    auth.clear();
    await auth.login({ email: 'admin@example.test', password: 'new-secret' });
    pendingBootstrap.resolve(successResponse({}, { csrf: `v1.${'x'.repeat(43)}` }));
    await rejected;
    assert.equal(refreshes, 1);
    assert.match(unsealForTest(readFileSync(statePath)), /refresh-2/);
    assert.equal((await auth.verifyAccessToken(accessToken(2)))?.sessionVersion, 2);
  });

  for (const operation of ['switchStaff', 'logout'] as const) {
    it(`repairs a pre-family CSRF companion once before ${operation}`, async () => {
      const statePath = tempStatePath();
      const repaired = `v1.${'r'.repeat(43)}`;
      const attempts: string[] = [];
      let bootstraps = 0;
      const auth = createHubAuthSession({
        hubUrl: 'https://hub.example.test',
        getStatePath: () => statePath,
        safeStorage,
        fetchImpl: (async (input, init) => {
          const url = String(input);
          if (url.includes('auth.login')) return loginResponse(1);
          if (url.includes('health.check')) {
            bootstraps++;
            assert.equal(init?.method, 'GET');
            assert.equal(new Headers(init?.headers).get('cookie'), 'puntovivo_refresh=refresh-1');
            return successResponse({}, { csrf: repaired });
          }
          const csrf = new Headers(init?.headers).get('x-csrf-token') ?? '';
          attempts.push(csrf);
          // The Hub rejects the legacy companion before any handler runs.
          if (csrf !== repaired) return csrfRejection();
          return operation === 'switchStaff'
            ? successResponse(
                {
                  token: accessToken(2),
                  user: {
                    id: 'user-1',
                    email: 'admin@example.test',
                    role: 'admin',
                    tenantId: 'tenant-1',
                  },
                  sessionExpiresAt: '2026-09-03T20:00:00.000Z',
                },
                { refresh: 'refresh-2' }
              )
            : successResponse({ success: true });
        }) as typeof fetch,
      });
      await auth.login({ email: 'admin@example.test', password: 'secret' });
      if (operation === 'switchStaff') {
        await auth.switchStaff({ targetUserId: 'cashier-2', pin: '246810' });
        const sealed = unsealForTest(readFileSync(statePath));
        assert.match(sealed, /refresh-2/);
        assert.match(sealed, new RegExp(repaired));
      } else {
        await auth.logout();
        assert.equal(existsSync(statePath), false);
      }
      assert.equal(bootstraps, 1);
      assert.deepEqual(attempts, ['csrf-1', repaired]);
    });
  }

  it('forwards the registered terminal on staff handoff', async () => {
    const statePath = tempStatePath();
    const initialToken = accessToken(1);
    const cashierToken = accessToken(2);
    const requests: Array<{ url: string; headers: Headers }> = [];
    const responses = [
      successResponse(
        {
          token: initialToken,
          user: {
            id: 'user-1',
            email: 'admin@example.test',
            role: 'admin',
            tenantId: 'tenant-1',
          },
        },
        { refresh: 'refresh-one', csrf: 'csrf-one' }
      ),
      successResponse(
        {
          token: cashierToken,
          user: {
            id: 'user-1',
            email: 'admin@example.test',
            role: 'admin',
            tenantId: 'tenant-1',
          },
          sessionExpiresAt: '2026-09-03T20:00:00.000Z',
        },
        { refresh: 'refresh-two', csrf: 'csrf-two' }
      ),
    ];
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      getDeviceId: async () => 'registered-terminal-1',
      safeStorage,
      fetchImpl: (async (input: string | URL | Request, init?: RequestInit) => {
        requests.push({ url: String(input), headers: new Headers(init?.headers) });
        return responses.shift()!;
      }) as typeof fetch,
    });

    await auth.login({ email: 'admin@example.test', password: 'secret' });
    await auth.switchStaff({ targetUserId: 'cashier-2', pin: '246810' });

    assert.match(requests[1]?.url ?? '', /auth\.switchStaff/);
    assert.equal(requests[1]?.headers.get('x-device-id'), 'registered-terminal-1');
  });

  it('keeps realtime connected when a staff handoff is rejected', async () => {
    const statePath = tempStatePath();
    const initialToken = accessToken(1);
    let streamCancelled = false;
    const stream = new ReadableStream<Uint8Array>({
      cancel() {
        streamCancelled = true;
      },
    });
    const responses = [
      successResponse(
        {
          token: initialToken,
          user: {
            id: 'user-1',
            email: 'admin@example.test',
            role: 'admin',
            tenantId: 'tenant-1',
          },
        },
        { refresh: 'refresh-one', csrf: 'csrf-one' }
      ),
      new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } }),
      new Response(
        JSON.stringify([
          {
            error: {
              json: {
                message: 'Cashier or PIN is invalid',
                data: { code: 'UNAUTHORIZED', httpStatus: 401 },
              },
            },
          },
        ]),
        { status: 401, headers: { 'content-type': 'application/json' } }
      ),
    ];
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      getDeviceId: async () => 'registered-terminal-1',
      safeStorage,
      fetchImpl: (async () => responses.shift()!) as typeof fetch,
    });

    await auth.login({ email: 'admin@example.test', password: 'secret' });
    const handle = auth.openRealtime({ collections: 'kds' }, () => {});
    await handle.opened;

    await assert.rejects(auth.switchStaff({ targetUserId: 'cashier-2', pin: 'wrong' }));
    assert.equal(streamCancelled, false);

    handle.close();
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(streamCancelled, true);
  });

  it('retains the sealed recovery credential when remote logout fails', async () => {
    const statePath = tempStatePath();
    const token = accessToken(1);
    const responses = [
      successResponse(
        {
          token,
          user: {
            id: 'user-1',
            email: 'admin@example.test',
            role: 'admin',
            tenantId: 'tenant-1',
          },
        },
        { refresh: 'refresh-one', csrf: 'csrf-one' }
      ),
      new Response(
        JSON.stringify([
          {
            error: {
              json: {
                message: 'Database is temporarily unavailable',
                data: { code: 'INTERNAL_SERVER_ERROR', httpStatus: 503 },
              },
            },
          },
        ]),
        { status: 503, headers: { 'content-type': 'application/json' } }
      ),
    ];
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      fetchImpl: (async () => responses.shift()!) as typeof fetch,
    });

    await auth.login({ email: 'admin@example.test', password: 'secret' });
    await assert.rejects(auth.logout(), /Database is temporarily unavailable/);

    assert.equal(existsSync(statePath), true);
    assert.equal((await auth.verifyAccessToken(token))?.userId, 'user-1');
  });

  it('deletes a rejected renewable session instead of retrying a dead credential', async () => {
    const statePath = tempStatePath();
    const token = accessToken(1);
    const responses = [
      successResponse(
        {
          token,
          user: {
            id: 'user-1',
            email: 'admin@example.test',
            role: 'admin',
            tenantId: 'tenant-1',
          },
        },
        { refresh: 'refresh-one', csrf: 'csrf-one' }
      ),
      unauthorizedResponse(),
    ];
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      fetchImpl: (async () => responses.shift()!) as typeof fetch,
    });
    await auth.login({ email: 'admin@example.test', password: 'secret' });
    await assert.rejects(auth.refresh(), /Refresh session is invalid or missing/);
    assert.equal(existsSync(statePath), false);
    assert.equal(await auth.verifyAccessToken(token), null);
  });

  it('replaces an existing sealed state through the Windows-safe rotation path', async () => {
    const statePath = tempStatePath();
    const responses = [
      successResponse(
        {
          token: accessToken(1),
          user: {
            id: 'user-1',
            email: 'admin@example.test',
            role: 'admin',
            tenantId: 'tenant-1',
          },
        },
        { refresh: 'refresh-one', csrf: 'csrf-one' }
      ),
      successResponse({ token: accessToken(2) }, { refresh: 'refresh-two' }),
    ];
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage: createSafeStorageStub({}, 'win32'),
      platform: 'win32',
      fetchImpl: (async () => responses.shift()!) as typeof fetch,
    });

    await auth.login({ email: 'admin@example.test', password: 'secret' });
    await auth.refresh();

    const state = JSON.parse(unsealForTest(readFileSync(statePath))) as {
      refreshToken: string;
    };
    assert.equal(state.refreshToken, 'refresh-two');
    assert.equal(existsSync(`${statePath}.tmp`), false);
    assert.equal(existsSync(`${statePath}.bak`), false);
  });

  it('removes unreadable sealed state when logout cannot decrypt it', async () => {
    const statePath = tempStatePath();
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      fetchImpl: (async () =>
        successResponse(
          {
            token: accessToken(1),
            user: {
              id: 'user-1',
              email: 'admin@example.test',
              role: 'admin',
              tenantId: 'tenant-1',
            },
          },
          { refresh: 'refresh-one', csrf: 'csrf-one' }
        )) as typeof fetch,
    });
    await auth.login({ email: 'admin@example.test', password: 'secret' });
    const unreadable = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage: {
        ...safeStorage,
        decryptStringAsync: async () => {
          throw new Error('keychain reset');
        },
      },
      fetchImpl: (async () => assert.fail('logout must not call the hub')) as typeof fetch,
    });

    const result = await captureHubAuthIpc(() => unreadable.logout());
    assert.deepEqual(result, {
      ok: false,
      error: {
        message: HUB_AUTH_LOCAL_FAILURE_CODE,
        errorCode: HUB_AUTH_LOCAL_FAILURE_CODE,
      },
    });
    assert.doesNotMatch(JSON.stringify(result), new RegExp(statePath.replaceAll('/', '\\/')));
    assert.doesNotMatch(JSON.stringify(result), /keychain reset|failed to decrypt/);
    assert.equal(existsSync(statePath), false);
  });

  it('gives up on a hub that never answers and keeps the sealed credential', async () => {
    const statePath = tempStatePath();
    let hang = false;
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      authTimeoutMs: 20,
      apiTimeoutMs: 20,
      fetchImpl: (async (_input: string | URL | Request, init?: RequestInit) => {
        if (!hang) {
          return successResponse(
            {
              token: accessToken(1),
              user: {
                id: 'user-1',
                email: 'admin@example.test',
                role: 'admin',
                tenantId: 'tenant-1',
              },
            },
            { refresh: 'refresh-one', csrf: 'csrf-one' }
          );
        }
        // A hub that accepted the socket and went silent: only the signal ends it.
        const signal = init?.signal;
        assert.ok(signal, 'every hub fetch must carry a timeout signal');
        return new Promise<Response>((_resolve, reject) => {
          signal.addEventListener('abort', () => reject(signal.reason), { once: true });
        });
      }) as typeof fetch,
    });
    await auth.login({ email: 'admin@example.test', password: 'secret' });
    hang = true;

    // Same bounded public shape as any other transport failure.
    assert.deepEqual(await captureHubAuthIpc(() => auth.refresh()), {
      ok: false,
      error: { message: HUB_AUTH_LOCAL_FAILURE_CODE, errorCode: HUB_AUTH_LOCAL_FAILURE_CODE },
    });
    assert.equal(existsSync(statePath), true, 'a timeout must not discard the refresh credential');
    await assert.rejects(
      auth.request({ path: '/api/trpc/health.check', method: 'GET', headers: {} }),
      { name: 'TimeoutError' }
    );
  });

  it('fails closed when secure storage is unavailable', async () => {
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: tempStatePath,
      safeStorage: { ...safeStorage, isAsyncEncryptionAvailable: async () => false },
      fetchImpl: (async () =>
        successResponse(
          {
            token: accessToken(1),
            user: {
              id: 'user-1',
              email: 'admin@example.test',
              role: 'admin',
              tenantId: 'tenant-1',
            },
          },
          { refresh: 'refresh-one', csrf: 'csrf-one' }
        )) as typeof fetch,
    });
    await assert.rejects(
      auth.login({ email: 'admin@example.test', password: 'secret' }),
      /OS keychain is unavailable/
    );
  });

  it('does not restore credentials cleared while the grant was being sealed', async () => {
    const statePath = tempStatePath();
    const token = accessToken(1);
    let releaseSeal!: () => void;
    let sealStarted!: () => void;
    const sealing = new Promise<void>(resolve => {
      sealStarted = resolve;
    });
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage: {
        ...safeStorage,
        encryptStringAsync: async plain => {
          sealStarted();
          await new Promise<void>(resolve => {
            releaseSeal = resolve;
          });
          return sealForTest(plain);
        },
      },
      fetchImpl: (async () =>
        successResponse(
          {
            token,
            user: {
              id: 'user-1',
              email: 'admin@example.test',
              role: 'admin',
              tenantId: 'tenant-1',
            },
          },
          { refresh: 'refresh-one', csrf: 'csrf-one' }
        )) as typeof fetch,
    });

    const login = auth.login({ email: 'admin@example.test', password: 'secret' });
    await sealing;
    auth.clear();
    releaseSeal();

    await assert.rejects(login, /active session changed/);
    assert.equal(existsSync(statePath), false);
    assert.equal(await auth.verifyAccessToken(token), null);
  });

  for (const migration of ['current', 'unsigned-companion', 'legacy-jwt'] as const) {
    it(`renews, switches staff and logs out against the real Fastify tRPC cookie contract (${migration})`, async () => {
      // Each in-memory authority gets a fresh fixture credential. Restore the
      // process seed override before driving the protocol so it cannot leak
      // into subsequent test boots or depend on a checked-in password.
      const fixturePassword = `Aa!${randomUUID()}`;
      const previousSeedPassword = process.env.PUNTOVIVO_DEV_ADMIN_PASSWORD;
      process.env.PUNTOVIVO_DEV_ADMIN_PASSWORD = fixturePassword;
      const server = await (async () => {
        try {
          return await createServer({ dbPath: ':memory:', verbose: false });
        } finally {
          if (previousSeedPassword === undefined) delete process.env.PUNTOVIVO_DEV_ADMIN_PASSWORD;
          else process.env.PUNTOVIVO_DEV_ADMIN_PASSWORD = previousSeedPassword;
        }
      })();
      assert.equal(process.env.PUNTOVIVO_DEV_ADMIN_PASSWORD, previousSeedPassword);
      const statePath = tempStatePath();
      let lastRequestHeaders: Record<string, string> = {};
      const injectFetch = (async (input: string | URL | Request, init?: RequestInit) => {
        const url = new URL(String(input));
        const requestHeaders = Object.fromEntries(new Headers(init?.headers).entries());
        lastRequestHeaders = requestHeaders;
        const response = await server.app.inject({
          method: (init?.method ?? 'GET') as 'GET' | 'POST',
          url: `${url.pathname}${url.search}`,
          headers: requestHeaders,
          ...(typeof init?.body === 'string' ? { payload: init.body } : {}),
        });
        const headers = new Headers();
        for (const [name, value] of Object.entries(response.headers)) {
          if (Array.isArray(value)) {
            for (const item of value) headers.append(name, item);
          } else if (value !== undefined) {
            headers.append(name, String(value));
          }
        }
        return new Response(response.body, { status: response.statusCode, headers });
      }) as typeof fetch;

      try {
        const first = createHubAuthSession({
          hubUrl: 'https://hub.example.test',
          getStatePath: () => statePath,
          safeStorage,
          fetchImpl: injectFetch,
        });
        const login = await first.login({
          email: 'admin@localhost',
          password: fixturePassword,
        });
        assert.equal(/^[^.]+\.[^.]+\.[^.]+$/.test(login.token), true);
        const firstState = JSON.parse(unsealForTest(readFileSync(statePath))) as {
          refreshToken: string;
          csrfToken: string;
        };
        const firstRefreshCredential = firstState.refreshToken;
        assert.equal(/^v1\.[A-Za-z0-9_-]{43}$/.test(firstState.csrfToken), true);
        assert.equal(readFileSync(statePath, 'utf8').includes(firstState.csrfToken), false);

        let activeDeviceId: string | null = null;
        if (migration !== 'current') {
          const prior = JSON.parse(unsealForTest(readFileSync(statePath)));
          prior.csrfToken = 'x'.repeat(43);
          if (migration === 'legacy-jwt') {
            const jwt = server.app.getDecorator<TestJwtSigner>('jwt');
            const decoded = jwt.decode(prior.refreshToken);
            assert.ok(decoded);
            const legacy = { ...decoded };
            for (const claim of ['familyId', 'jti', 'iat', 'exp']) delete legacy[claim];
            prior.refreshToken = jwt.sign(legacy, { expiresIn: '7d' });
          }
          writeFileSync(statePath, sealForTest(JSON.stringify(prior)));
        }
        const restarted = createHubAuthSession({
          hubUrl: 'https://hub.example.test',
          getStatePath: () => statePath,
          getDeviceId: async () => activeDeviceId,
          safeStorage,
          fetchImpl: injectFetch,
        });
        const renewed = await restarted.refresh();
        const refreshRequestHeaders = { ...lastRequestHeaders };
        const rotatedState = JSON.parse(unsealForTest(readFileSync(statePath))) as {
          refreshToken: string;
          csrfToken: string;
        };
        assert.equal(rotatedState.refreshToken !== firstRefreshCredential, true);
        assert.equal(rotatedState.csrfToken === firstState.csrfToken, migration !== 'legacy-jwt');
        assert.equal(
          /^v1\.[A-Za-z0-9_-]{43}$/.test(refreshRequestHeaders['x-csrf-token'] ?? ''),
          true
        );
        assert.equal(
          refreshRequestHeaders.cookie?.includes(
            `puntovivo_csrf=${refreshRequestHeaders['x-csrf-token']}`
          ),
          true
        );
        assert.equal((await restarted.verifyAccessToken(renewed.token))?.email, 'admin@localhost');
        const proxied = await restarted.request({
          path: '/api/trpc/auth.me?batch=1&input=%7B%7D',
          method: 'GET',
          headers: {
            authorization: `Bearer ${renewed.token}`,
            cookie: 'renderer-cookie-must-not-cross',
            'x-csrf-token': 'renderer-csrf-must-not-cross',
            'x-correlation-id': 'hub-proxy-test',
          },
        });
        assert.equal(proxied.status, 200);
        assert.equal(proxied.headers['set-cookie'] === undefined, true);
        assert.equal(lastRequestHeaders.cookie === undefined, true);
        assert.equal(lastRequestHeaders['x-csrf-token'] === undefined, true);
        assert.equal(lastRequestHeaders['x-correlation-id'], 'hub-proxy-test');

        async function postAsAdmin<T>(
          procedure: string,
          input: unknown,
          critical = false
        ): Promise<T> {
          const response = await restarted.request({
            path: `/api/trpc/${procedure}?batch=1`,
            method: 'POST',
            headers: {
              authorization: `Bearer ${renewed.token}`,
              'content-type': 'application/json',
              ...(activeDeviceId ? { 'x-device-id': activeDeviceId } : {}),
              ...(critical
                ? {
                    'x-puntovivo-envelope': JSON.stringify({
                      operationId: randomUUID(),
                      idempotencyKey: randomUUID(),
                      clientCreatedAt: new Date().toISOString(),
                    }),
                  }
                : {}),
            },
            body: JSON.stringify({ '0': input }),
          });
          assert.equal(response.status, 200);
          const envelope = JSON.parse(response.body) as Array<{ result?: { data?: T } }>;
          const data = envelope[0]?.result?.data;
          assert.ok(data);
          return data;
        }

        const device = await postAsAdmin<{ deviceId: string }>('auth.registerDevice', {
          kind: 'hub_client',
          name: 'Hub CSRF handoff test',
        });
        activeDeviceId = device.deviceId;
        await postAsAdmin('auth.generateRecoveryCode', { currentPassword: fixturePassword });
        await postAsAdmin('auth.confirmRecoveryCodes', {});
        const cashier = await postAsAdmin<{ id: string }>(
          'users.create',
          {
            email: `hub-cashier-${randomUUID()}@example.test`,
            name: 'Hub Cashier',
            password: `Aa!${randomUUID()}`,
            role: 'cashier',
            isActive: true,
          },
          true
        );
        await postAsAdmin('users.setStaffPin', { id: cashier.id, pin: '246810' }, true);

        const handoff = await restarted.switchStaff({ targetUserId: cashier.id, pin: '246810' });
        const handoffState = JSON.parse(unsealForTest(readFileSync(statePath))) as {
          refreshToken: string;
          csrfToken: string;
        };
        assert.equal(handoffState.refreshToken !== rotatedState.refreshToken, true);
        assert.equal(handoffState.csrfToken !== rotatedState.csrfToken, true);
        assert.equal(lastRequestHeaders['x-device-id'] === activeDeviceId, true);
        assert.equal((await restarted.verifyAccessToken(handoff.token))?.userId, cashier.id);
        assert.equal(await restarted.verifyAccessToken(renewed.token), null);

        const cashierRenewed = await restarted.refresh();
        const cashierState = JSON.parse(unsealForTest(readFileSync(statePath))) as {
          csrfToken: string;
        };
        assert.equal(cashierState.csrfToken === handoffState.csrfToken, true);
        assert.equal((await restarted.verifyAccessToken(cashierRenewed.token))?.userId, cashier.id);
        await assert.rejects(
          restarted.request({ path: '/api/../admin', method: 'GET', headers: {} }),
          /escaped the configured hub/
        );
        await restarted.logout();
        assert.equal(existsSync(statePath), false);
        assert.equal(await restarted.verifyAccessToken(cashierRenewed.token), null);
      } finally {
        await server.close();
      }
    });
  }

  it('streams Store Hub realtime with Bearer refresh, replay cursor, and shared framing', async () => {
    const statePath = tempStatePath();
    const firstToken = accessToken(1);
    const refreshedToken = accessToken(2);
    const requests: Array<{ url: string; headers: Headers }> = [];
    let rejectedStreamCancelled = false;
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        const encoder = new TextEncoder();
        controller.enqueue(encoder.encode('event: kds.order.'));
        controller.enqueue(encoder.encode('updated\nid: 12\ndata: {"ready":true}\n\n'));
        controller.close();
      },
    });
    const responses = [
      successResponse(
        {
          token: firstToken,
          user: {
            id: 'user-1',
            email: 'admin@example.test',
            role: 'admin',
            tenantId: 'tenant-1',
          },
        },
        { refresh: 'refresh-one', csrf: 'csrf-one' }
      ),
      new Response(
        new ReadableStream({
          cancel() {
            rejectedStreamCancelled = true;
          },
        }),
        { status: 401 }
      ),
      successResponse({ token: refreshedToken }, { refresh: 'refresh-two' }),
      new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } }),
    ];
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      fetchImpl: (async (input: string | URL | Request, init?: RequestInit) => {
        requests.push({ url: String(input), headers: new Headers(init?.headers) });
        const response = responses.shift();
        assert.ok(response);
        return response;
      }) as typeof fetch,
    });
    await auth.login({ email: 'admin@example.test', password: 'secret' });

    const messages: HubRealtimeMessage[] = [];
    const closed = new Promise<void>(resolve => {
      const handle = auth.openRealtime({ collections: 'kds', lastEventId: '11' }, message => {
        messages.push(message);
        if (message.kind === 'closed') resolve();
      });
      void handle.opened;
    });
    await closed;

    assert.equal(requests[1]?.headers.get('authorization'), `Bearer ${firstToken}`);
    assert.equal(rejectedStreamCancelled, true);
    assert.equal(requests[1]?.headers.get('last-event-id'), '11');
    assert.equal(requests[3]?.headers.get('authorization'), `Bearer ${refreshedToken}`);
    assert.match(requests[3]?.url ?? '', /collections=kds/);
    assert.deepEqual(messages, [
      { kind: 'open' },
      {
        kind: 'event',
        event: {
          event: 'kds.order.updated',
          id: '12',
          data: '{"ready":true}',
        },
      },
      { kind: 'closed' },
    ]);
  });

  it('rejects arbitrary realtime targets and closes active streams on logout', async () => {
    const statePath = tempStatePath();
    const token = accessToken(1);
    let streamCancelled = false;
    const responses = [
      successResponse(
        {
          token,
          user: {
            id: 'user-1',
            email: 'admin@example.test',
            role: 'admin',
            tenantId: 'tenant-1',
          },
        },
        { refresh: 'refresh-one', csrf: 'csrf-one' }
      ),
      new Response(
        new ReadableStream({
          cancel() {
            streamCancelled = true;
          },
        }),
        { status: 200, headers: { 'content-type': 'text/event-stream' } }
      ),
      successResponse({ ok: true }),
    ];
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      fetchImpl: (async () => responses.shift()!) as typeof fetch,
    });
    await auth.login({ email: 'admin@example.test', password: 'secret' });

    assert.throws(
      () => auth.openRealtime({ collections: '../admin' }, () => {}),
      /collections are invalid/
    );
    assert.throws(
      () => auth.openRealtime({ collections: `kds${'x'.repeat(254)}` }, () => {}),
      /collections are invalid/
    );
    assert.throws(
      () => auth.openRealtime({ collections: 'kds', lastEventId: '1'.repeat(21) }, () => {}),
      /cursor is invalid/
    );
    const handle = auth.openRealtime({ collections: 'kds' }, () => {});
    await handle.opened;
    await auth.logout();
    await new Promise(resolve => setImmediate(resolve));

    assert.equal(streamCancelled, true);
  });

  it('lets a hub client recover a forgotten password with a code before signing in', async () => {
    const [fixturePassword, recoveredPassword] = [randomCredential(), randomCredential()];
    const previousSeedPassword = process.env.PUNTOVIVO_DEV_ADMIN_PASSWORD;
    process.env.PUNTOVIVO_DEV_ADMIN_PASSWORD = fixturePassword;
    const server = await (async () => {
      try {
        return await createServer({ dbPath: ':memory:', verbose: false });
      } finally {
        if (previousSeedPassword === undefined) delete process.env.PUNTOVIVO_DEV_ADMIN_PASSWORD;
        else process.env.PUNTOVIVO_DEV_ADMIN_PASSWORD = previousSeedPassword;
      }
    })();
    const injectFetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const url = new URL(String(input));
      const response = await server.app.inject({
        method: (init?.method ?? 'GET') as 'GET' | 'POST',
        url: `${url.pathname}${url.search}`,
        headers: Object.fromEntries(new Headers(init?.headers).entries()),
        ...(typeof init?.body === 'string' ? { payload: init.body } : {}),
      });
      const headers = new Headers();
      for (const [name, value] of Object.entries(response.headers)) {
        if (Array.isArray(value)) for (const item of value) headers.append(name, item);
        else if (value !== undefined) headers.append(name, String(value));
      }
      return new Response(response.body, { status: response.statusCode, headers });
    }) as typeof fetch;
    const session = () =>
      createHubAuthSession({
        hubUrl: 'https://hub.example.test',
        getStatePath: tempStatePath,
        safeStorage,
        fetchImpl: injectFetch,
      });

    try {
      const owner = session();
      const login = await owner.login({ email: 'admin@localhost', password: fixturePassword });
      const generated = await owner.request({
        path: '/api/trpc/auth.generateRecoveryCode?batch=1',
        method: 'POST',
        headers: { authorization: `Bearer ${login.token}`, 'content-type': 'application/json' },
        body: JSON.stringify({ '0': { currentPassword: fixturePassword } }),
      });
      assert.equal(generated.status, 200);
      const [batch] = JSON.parse(generated.body) as Array<{ result: { data: { code: string } } }>;
      assert.ok(batch);
      const code = batch.result.data.code;

      // A locked-out client has no grant: the bridge forwards the public
      // pre-auth mutation exactly as the renderer's tRPC link sends it.
      const recovered = await session().request({
        path: '/api/trpc/auth.recoverWithCode?batch=1',
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          '0': { email: 'admin@localhost', recoveryCode: code, newPassword: recoveredPassword },
        }),
      });
      assert.equal(recovered.status, 200);

      await assert.rejects(
        session().login({ email: 'admin@localhost', password: fixturePassword })
      );
      const reopened = session();
      const relogin = await reopened.login({
        email: 'admin@localhost',
        password: recoveredPassword,
      });
      assert.equal((await reopened.verifyAccessToken(relogin.token))?.email, 'admin@localhost');
    } finally {
      await server.close();
    }
  });

  it('pins x-device-id and leaves the site to the server, which owns the pairing', async () => {
    const captured: { headers: Headers | null } = { headers: null };
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      credentialPersistence: 'memory',
      getDeviceId: async () => 'device-paired-a',
      fetchImpl: (async (_input: string | URL | Request, init?: RequestInit) => {
        captured.headers = new Headers(init?.headers);
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }) as typeof fetch,
    });

    const response = await auth.request({
      path: '/api/trpc/sites.list',
      method: 'GET',
      headers: {
        'x-device-id': 'spoofed-device',
        'x-site-id': 'site-b',
      },
    });

    assert.equal(response.status, 200);
    assert.equal(captured.headers?.get('x-device-id'), 'device-paired-a');
    assert.equal(captured.headers?.get('x-site-id'), 'site-b');
  });

  it('keeps the renderer device id while main has none, so the hub can still check it', async () => {
    let sent: Headers | null = null;
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      credentialPersistence: 'memory',
      getDeviceId: async () => null,
      fetchImpl: (async (_input: string | URL | Request, init?: RequestInit) => {
        sent = new Headers(init?.headers);
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }) as typeof fetch,
    });
    await auth.request({
      path: '/api/trpc/sites.list',
      method: 'GET',
      headers: { 'x-device-id': 'device-paired-a' },
    });
    assert.equal((sent as Headers | null)?.get('x-device-id'), 'device-paired-a');
  });

  it('cancela el cuerpo de la respuesta SSE si se cierra la suscripción durante el handshake', async () => {
    const statePath = tempStatePath();
    const pendingFetch = createDeferred<Response>();
    const fetchStarted = createDeferred<void>();
    let cancelled = false;
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      fetchImpl: (async input => {
        if (String(input).includes('auth.login')) return loginResponse(1);
        fetchStarted.resolve();
        return pendingFetch.promise;
      }) as typeof fetch,
    });
    await auth.login({ email: 'admin@example.test', password: 'secret' });

    const handle = auth.openRealtime({ collections: 'sales' }, () => {});
    await fetchStarted.promise;
    handle.close();

    const body = new ReadableStream<Uint8Array>({
      cancel() {
        cancelled = true;
      },
    });
    pendingFetch.resolve(
      new Response(body, {
        status: 200,
        headers: { 'content-type': 'text/event-stream' },
      })
    );
    await handle.opened;
    assert.equal(cancelled, true);
  });

  it('aborta la conexión realtime cuando el Hub no responde antes de authTimeoutMs', async () => {
    const statePath = tempStatePath();
    const auth = createHubAuthSession({
      hubUrl: 'https://hub.example.test',
      getStatePath: () => statePath,
      safeStorage,
      authTimeoutMs: 40,
      fetchImpl: (async (input, init) => {
        if (String(input).includes('auth.login')) return loginResponse(1);
        return await new Promise<Response>((_resolve, reject) => {
          init?.signal?.addEventListener('abort', () => reject(new Error('aborted')), {
            once: true,
          });
        });
      }) as typeof fetch,
    });
    await auth.login({ email: 'admin@example.test', password: 'secret' });

    const handle = auth.openRealtime({ collections: 'sales' }, () => {});
    await assert.rejects(handle.opened, /realtime connect timed out/i);
  });
});

/** Policy-compliant throwaway credential, unique per test run. */
function randomCredential(): string {
  return ['Aa!', randomUUID()].join('');
}

function createDeferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(complete => {
    resolve = complete;
  });
  return { promise, resolve };
}
