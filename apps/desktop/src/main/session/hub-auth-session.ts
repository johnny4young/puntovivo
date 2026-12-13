/**
 * Renewable authentication custody for Electron main.
 *
 * A packaged renderer uses a custom origin, so it cannot reliably own the
 * authority's strict refresh cookie. Main keeps refresh + CSRF together and
 * returns only short-lived access tokens. Hub clients seal credentials with
 * safeStorage; the embedded authority uses memory only, ending at app exit.
 */
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { dirname } from 'node:path';
import {
  createModuleLogger,
  createSseParser,
  type ParsedSseEvent,
} from '@puntovivo/server/desktop-main';
import { openString, sealString, type SafeStorageLike } from '../db-key-store.ts';
import type { AccessTokenVerifier, DesktopSessionIdentity } from './desktopSession.js';

const REFRESH_COOKIE_NAME = 'puntovivo_refresh';
const CSRF_COOKIE_NAME = 'puntovivo_csrf';
const CSRF_HEADER_NAME = 'x-csrf-token';

export const HUB_AUTH_STATE_FILE = 'hub-auth-session.v1.enc';
export const HUB_AUTH_LOCAL_FAILURE_CODE = 'STORE_HUB_LOCAL_SESSION_ERROR';

// A hub that accepts the connection and never answers must not pin the caller.
// Auth matches the hub's own request ceiling; proxied calls outlive its
// longest handler so the hub, not the proxy, ends a slow one.
export const HUB_AUTH_TIMEOUT_MS = 30_000;
export const HUB_API_TIMEOUT_MS = 120_000;

const hubAuthLog = createModuleLogger('desktop-hub-auth');

export interface HubLoginInput {
  email: string;
  password: string;
}

export interface HubSwitchStaffInput {
  targetUserId: string;
  pin: string;
}

export interface HubAccessGrant {
  token: string;
  sessionExpiresAt?: string;
}

export interface HubApiRequest {
  path: string;
  method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';
  headers: Record<string, string>;
  body?: string;
}

export interface HubApiResponse {
  status: number;
  headers: Record<string, string>;
  body: string;
}

export interface HubRealtimeInput {
  collections: string;
  lastEventId?: string;
}

export type HubRealtimeMessage =
  | { kind: 'open' }
  | { kind: 'event'; event: ParsedSseEvent }
  | { kind: 'closed' }
  | { kind: 'error'; message: string; status?: number };

export interface HubRealtimeHandle {
  opened: Promise<void>;
  close(): void;
}

export interface HubAuthErrorShape {
  message: string;
  errorCode?: string;
  trpcCode?: string;
  status?: number;
}

export type HubAuthIpcResult<T> = { ok: true; data: T } | { ok: false; error: HubAuthErrorShape };

interface HubAuthUser {
  id: string;
  email: string;
  role: string;
  tenantId: string;
}

interface StoredHubAuthState {
  version: 1;
  hubUrl: string;
  refreshToken: string;
  csrfToken: string;
  identity: DesktopSessionIdentity;
}

interface TrpcEnvelope<T> {
  result?: { data?: T };
  error?: {
    message?: string;
    data?: { code?: string; errorCode?: string; httpStatus?: number };
    json?: {
      message?: string;
      data?: { code?: string; errorCode?: string; httpStatus?: number };
    };
  };
}

export class HubAuthRemoteError extends Error {
  readonly errorCode: string | undefined;
  readonly trpcCode: string | undefined;
  readonly status: number | undefined;

  constructor(shape: HubAuthErrorShape) {
    super(shape.message);
    this.name = 'HubAuthRemoteError';
    this.errorCode = shape.errorCode;
    this.trpcCode = shape.trpcCode;
    this.status = shape.status;
  }
}

interface AuthSessionBaseOptions {
  hubUrl: string;
  /** Registered terminal id forwarded on device-scoped identity handoffs. */
  getDeviceId?: () => Promise<string | null>;
  /** Paired site id pinned by the trusted main process for multi-site isolation. */
  getPairedSiteId?: () => Promise<string | null> | string | null;
  allowInsecureLoopback?: boolean;
  platform?: NodeJS.Platform;
  fetchImpl?: typeof fetch;
  /** Test seams; production uses the module ceilings. */
  authTimeoutMs?: number;
  apiTimeoutMs?: number;
}

export type CreateHubAuthSessionOptions = AuthSessionBaseOptions &
  (
    | { credentialPersistence: 'memory' }
    | {
        credentialPersistence?: 'encrypted';
        getStatePath: () => string;
        safeStorage: SafeStorageLike;
      }
  );

export interface HubAuthSession {
  login(input: HubLoginInput): Promise<HubAccessGrant>;
  refresh(): Promise<HubAccessGrant>;
  switchStaff(input: HubSwitchStaffInput): Promise<HubAccessGrant>;
  logout(): Promise<void>;
  request(input: HubApiRequest): Promise<HubApiResponse>;
  openRealtime(
    input: HubRealtimeInput,
    onMessage: (message: HubRealtimeMessage) => void
  ): HubRealtimeHandle;
  clear(): void;
  verifyAccessToken: AccessTokenVerifier;
}

const HUB_API_REQUEST_HEADERS = new Set([
  'accept',
  'authorization',
  'content-type',
  'x-correlation-id',
  'x-device-id',
  'x-puntovivo-envelope',
  'x-site-id',
]);

const HUB_API_RESPONSE_HEADERS = new Set([
  'retry-after',
  'content-disposition',
  'content-type',
  'x-correlation-id',
]);

function isLoopbackHost(hostname: string): boolean {
  return hostname === 'localhost' || hostname === '127.0.0.1' || hostname === '[::1]';
}

export function normalizeHubAuthUrl(raw: string, allowInsecureLoopback = false): string {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    throw new Error('PUNTOVIVO_HUB_URL must be a valid absolute URL');
  }
  if (url.username || url.password) {
    throw new Error('PUNTOVIVO_HUB_URL must not contain embedded credentials');
  }
  if (url.protocol !== 'https:') {
    const allowedDevUrl =
      allowInsecureLoopback && url.protocol === 'http:' && isLoopbackHost(url.hostname);
    if (!allowedDevUrl) {
      throw new Error(
        'PUNTOVIVO_HUB_URL must use HTTPS; HTTP is allowed only for loopback development'
      );
    }
  }
  url.hash = '';
  url.search = '';
  return url.toString().replace(/\/+$/, '');
}

async function assertSafeStorage(
  safeStorage: SafeStorageLike,
  platform: NodeJS.Platform
): Promise<void> {
  if (!(await safeStorage.isAsyncEncryptionAvailable())) {
    throw new Error('OS keychain is unavailable; refusing to persist Store Hub credentials');
  }
  if (platform === 'linux' && safeStorage.getSelectedStorageBackend?.() === 'basic_text') {
    throw new Error(
      'Linux safeStorage selected the insecure basic_text backend; refusing to persist Store Hub credentials'
    );
  }
}

function parseCookie(headers: Headers, name: string): string | null {
  const values =
    typeof headers.getSetCookie === 'function'
      ? headers.getSetCookie()
      : headers.get('set-cookie')
        ? [headers.get('set-cookie')!]
        : [];
  for (const value of values) {
    const match = value.match(new RegExp(`(?:^|,\\s*)${name}=([^;,]+)`));
    if (match?.[1]) return match[1];
  }
  return null;
}

function toIdentity(user: HubAuthUser, accessToken: string): DesktopSessionIdentity {
  let tokenIdentity: DesktopSessionIdentity | null = null;
  try {
    const payloadPart = accessToken.split('.')[1];
    if (payloadPart) {
      const payload = JSON.parse(Buffer.from(payloadPart, 'base64url').toString('utf8')) as {
        userId?: unknown;
        tenantId?: unknown;
        email?: unknown;
        role?: unknown;
        sessionVersion?: unknown;
      };
      if (
        typeof payload.userId === 'string' &&
        typeof payload.tenantId === 'string' &&
        typeof payload.email === 'string' &&
        typeof payload.role === 'string' &&
        typeof payload.sessionVersion === 'number' &&
        Number.isInteger(payload.sessionVersion)
      ) {
        tokenIdentity = {
          userId: payload.userId,
          tenantId: payload.tenantId,
          email: payload.email,
          role: payload.role,
          sessionVersion: payload.sessionVersion,
        };
      }
    }
  } catch {
    // Fall through to the response identity below. The response came from the
    // fixed hub URL; the JWT decode is a consistency check, not verification.
  }
  if (
    tokenIdentity &&
    (tokenIdentity.userId !== user.id ||
      tokenIdentity.tenantId !== user.tenantId ||
      tokenIdentity.email !== user.email ||
      tokenIdentity.role !== user.role)
  ) {
    throw new Error('Store Hub returned inconsistent access-token identity');
  }
  return {
    userId: user.id,
    tenantId: user.tenantId,
    email: user.email,
    role: user.role,
    sessionVersion: tokenIdentity?.sessionVersion ?? 0,
  };
}

const ACCESS_RENEWAL_SKEW_MS = 30_000;

/** True when the access token is absent, unreadable, or about to expire. */
function accessTokenNeedsRenewal(accessToken: string | null): boolean {
  const payloadPart = accessToken?.split('.')[1];
  if (!payloadPart) return true;
  try {
    const { exp } = JSON.parse(Buffer.from(payloadPart, 'base64url').toString('utf8')) as {
      exp?: unknown;
    };
    return typeof exp !== 'number' || exp * 1000 - Date.now() <= ACCESS_RENEWAL_SKEW_MS;
  } catch {
    return true;
  }
}

function refreshIdentity(
  previous: DesktopSessionIdentity,
  accessToken: string
): DesktopSessionIdentity {
  const payloadPart = accessToken.split('.')[1];
  if (!payloadPart) return previous;
  try {
    const payload = JSON.parse(Buffer.from(payloadPart, 'base64url').toString('utf8')) as {
      userId?: unknown;
      tenantId?: unknown;
      email?: unknown;
      role?: unknown;
      sessionVersion?: unknown;
    };
    if (
      typeof payload.userId !== 'string' ||
      typeof payload.tenantId !== 'string' ||
      typeof payload.email !== 'string' ||
      typeof payload.role !== 'string' ||
      typeof payload.sessionVersion !== 'number' ||
      !Number.isInteger(payload.sessionVersion)
    ) {
      return previous;
    }
    if (payload.userId !== previous.userId || payload.tenantId !== previous.tenantId) {
      throw new Error('Store Hub returned inconsistent refreshed access-token identity');
    }
    return {
      userId: payload.userId,
      tenantId: payload.tenantId,
      email: payload.email,
      role: payload.role,
      sessionVersion: payload.sessionVersion,
    };
  } catch (error) {
    if (error instanceof Error && error.message.startsWith('Store Hub returned')) throw error;
    // Test doubles and legacy grants may omit decodable JWT claims. Keeping
    // the previously authenticated identity is safer than accepting a partial
    // renderer-supplied shape.
    return previous;
  }
}

function errorShape(error: unknown): HubAuthErrorShape {
  if (error instanceof HubAuthRemoteError) {
    return {
      message: error.message,
      ...(error.errorCode ? { errorCode: error.errorCode } : {}),
      ...(error.trpcCode ? { trpcCode: error.trpcCode } : {}),
      ...(error.status ? { status: error.status } : {}),
    };
  }
  // Filesystem, keychain, parsing and unexpected transport errors may carry a
  // local userData path or other main-process diagnostics. Keep that evidence
  // in the main log, but cross the IPC boundary with one bounded public code.
  hubAuthLog.error({ err: error }, 'Store Hub authentication operation failed locally');
  return {
    message: HUB_AUTH_LOCAL_FAILURE_CODE,
    errorCode: HUB_AUTH_LOCAL_FAILURE_CODE,
  };
}

export async function captureHubAuthIpc<T>(
  operation: () => Promise<T>
): Promise<HubAuthIpcResult<T>> {
  try {
    return { ok: true, data: await operation() };
  } catch (error) {
    return { ok: false, error: errorShape(error) };
  }
}

export function createHubAuthSession(options: CreateHubAuthSessionOptions): HubAuthSession {
  const fetchImpl = options.fetchImpl ?? fetch;
  const authTimeoutMs = options.authTimeoutMs ?? HUB_AUTH_TIMEOUT_MS;
  const apiTimeoutMs = options.apiTimeoutMs ?? HUB_API_TIMEOUT_MS;
  const platform = options.platform ?? process.platform;
  const hubUrl = normalizeHubAuthUrl(options.hubUrl, options.allowInsecureLoopback ?? false);
  let currentAccessToken: string | null = null;
  let currentIdentity: DesktopSessionIdentity | null = null;
  let generation = 0;
  let refreshInFlight: { generation: number; promise: Promise<HubAccessGrant> } | null = null;

  function requireGeneration(expected: number): void {
    if (expected !== generation)
      throw new HubAuthRemoteError({
        message: 'The active session changed. Verify your current session again.',
        trpcCode: 'CONFLICT',
        status: 409,
      });
  }
  const realtimeClosers = new Set<() => void>();

  function closeRealtimeConnections(): void {
    for (const close of [...realtimeClosers]) close();
    realtimeClosers.clear();
  }

  let memoryState: StoredHubAuthState | null = null;

  function removeStateFile(): void {
    if (options.credentialPersistence === 'memory') {
      memoryState = null;
      return;
    }
    const path = options.getStatePath();
    for (const candidate of [path, `${path}.tmp`, `${path}.bak`]) {
      if (existsSync(candidate)) unlinkSync(candidate);
    }
  }

  function writeSealedState(path: string, sealed: Buffer): void {
    mkdirSync(dirname(path), { recursive: true });
    const tmpPath = `${path}.tmp`;
    if (existsSync(tmpPath)) unlinkSync(tmpPath);
    writeFileSync(tmpPath, sealed, { flag: 'wx' });
    try {
      chmodSync(tmpPath, 0o600);
    } catch {
      // Windows ACL + DPAPI remain the primary boundary.
    }
    const backupPath = `${path}.bak`;
    try {
      if (platform === 'win32' && existsSync(path)) {
        if (existsSync(backupPath)) unlinkSync(backupPath);
        renameSync(path, backupPath);
        try {
          renameSync(tmpPath, path);
        } catch (error) {
          renameSync(backupPath, path);
          throw error;
        }
        try {
          unlinkSync(backupPath);
        } catch {
          // The new state is already installed. A stale encrypted backup is
          // removed on the next load or explicit clear.
        }
      } else {
        renameSync(tmpPath, path);
      }
    } catch (error) {
      try {
        if (existsSync(tmpPath)) unlinkSync(tmpPath);
      } catch {
        // Surface the rename failure.
      }
      throw error;
    }
  }

  async function loadState(): Promise<StoredHubAuthState | null> {
    if (options.credentialPersistence === 'memory') return memoryState;
    const path = options.getStatePath();
    const tmpPath = `${path}.tmp`;
    const backupPath = `${path}.bak`;
    if (!existsSync(path) && existsSync(tmpPath)) {
      renameSync(tmpPath, path);
      if (existsSync(backupPath)) {
        try {
          unlinkSync(backupPath);
        } catch {
          // The recovered current state remains authoritative.
        }
      }
    } else if (!existsSync(path) && existsSync(backupPath)) {
      renameSync(backupPath, path);
    } else if (existsSync(path) && existsSync(backupPath)) {
      try {
        unlinkSync(backupPath);
      } catch {
        // The current state remains authoritative.
      }
    }
    if (!existsSync(path)) return null;
    await assertSafeStorage(options.safeStorage, platform);
    let parsed: unknown;
    try {
      parsed = JSON.parse(await openString(options.safeStorage, readFileSync(path)));
    } catch (error) {
      throw new Error(`failed to decrypt Store Hub credentials at ${path}`, { cause: error });
    }
    if (!parsed || typeof parsed !== 'object')
      throw new Error('invalid Store Hub credential state');
    const state = parsed as Partial<StoredHubAuthState>;
    if (
      state.version !== 1 ||
      state.hubUrl !== hubUrl ||
      typeof state.refreshToken !== 'string' ||
      typeof state.csrfToken !== 'string' ||
      !state.identity ||
      typeof state.identity.userId !== 'string' ||
      typeof state.identity.tenantId !== 'string' ||
      typeof state.identity.email !== 'string' ||
      typeof state.identity.role !== 'string' ||
      typeof state.identity.sessionVersion !== 'number' ||
      !Number.isInteger(state.identity.sessionVersion)
    ) {
      throw new Error('invalid or mismatched Store Hub credential state');
    }
    return state as StoredHubAuthState;
  }

  async function call<T>(
    procedure: string,
    input: unknown,
    auth?: { accessToken?: string; state?: StoredHubAuthState; deviceId?: string }
  ): Promise<{ data: T; headers: Headers }> {
    const headers = new Headers({ 'content-type': 'application/json' });
    if (auth?.accessToken) headers.set('authorization', `Bearer ${auth.accessToken}`);
    if (auth?.deviceId) headers.set('x-device-id', auth.deviceId);
    if (auth?.state) {
      headers.set(
        'cookie',
        `${REFRESH_COOKIE_NAME}=${auth.state.refreshToken}; ${CSRF_COOKIE_NAME}=${auth.state.csrfToken}`
      );
      headers.set(CSRF_HEADER_NAME, auth.state.csrfToken);
    }
    const response = await fetchImpl(`${hubUrl}/api/trpc/${procedure}?batch=1`, {
      method: 'POST',
      headers,
      body: input === undefined ? '{}' : JSON.stringify({ '0': input }),
      signal: AbortSignal.timeout(authTimeoutMs),
    });
    let envelope: TrpcEnvelope<T> | undefined;
    try {
      const body = (await response.json()) as TrpcEnvelope<T> | TrpcEnvelope<T>[];
      envelope = Array.isArray(body) ? body[0] : body;
    } catch (error) {
      // A body cut off by the timeout is a transport failure, not a hub answer.
      if (error instanceof Error && error.name === 'TimeoutError') throw error;
      throw new HubAuthRemoteError({
        message: `Store Hub returned an invalid authentication response (${response.status})`,
        status: response.status,
      });
    }
    const remoteError = envelope?.error?.json ?? envelope?.error;
    if (!response.ok || remoteError || envelope?.result?.data === undefined) {
      throw new HubAuthRemoteError({
        message: remoteError?.message ?? `Store Hub authentication failed (${response.status})`,
        ...(remoteError?.data?.errorCode ? { errorCode: remoteError.data.errorCode } : {}),
        ...(remoteError?.data?.code ? { trpcCode: remoteError.data.code } : {}),
        status: remoteError?.data?.httpStatus ?? response.status,
      });
    }
    return { data: envelope.result.data, headers: response.headers };
  }

  async function request(input: HubApiRequest): Promise<HubApiResponse> {
    if (!input.path.startsWith('/api/') || input.path.startsWith('//')) {
      throw new Error('Store Hub proxy accepts only relative /api/ paths');
    }
    const target = new URL(input.path, `${hubUrl}/`);
    if (target.origin !== new URL(hubUrl).origin || !target.pathname.startsWith('/api/')) {
      throw new Error('Store Hub proxy target escaped the configured hub');
    }

    const headers = new Headers();
    for (const [name, value] of Object.entries(input.headers)) {
      const normalizedName = name.toLowerCase();
      if (HUB_API_REQUEST_HEADERS.has(normalizedName)) {
        headers.set(normalizedName, value);
      }
    }
    // Never trust renderer-supplied device identity when main owns it.
    headers.delete('x-device-id');
    let pinnedDeviceId: string | null = null;
    try {
      pinnedDeviceId = (await options.getDeviceId?.())?.trim() || null;
    } catch {
      pinnedDeviceId = null;
    }
    if (pinnedDeviceId) {
      headers.set('x-device-id', pinnedDeviceId);
    }
    let pinnedSiteId: string | null = null;
    try {
      pinnedSiteId = (await options.getPairedSiteId?.())?.trim() || null;
    } catch {
      pinnedSiteId = null;
    }
    if (pinnedSiteId) {
      headers.set('x-site-id', pinnedSiteId);
    }
    const response = await fetchImpl(target, {
      method: input.method,
      headers,
      ...(input.body !== undefined && input.method !== 'GET' ? { body: input.body } : {}),
      signal: AbortSignal.timeout(apiTimeoutMs),
    });
    const responseHeaders: Record<string, string> = {};
    for (const [name, value] of response.headers.entries()) {
      if (HUB_API_RESPONSE_HEADERS.has(name.toLowerCase())) {
        responseHeaders[name.toLowerCase()] = value;
      }
    }
    return {
      status: response.status,
      headers: responseHeaders,
      body: await response.text(),
    };
  }

  function openRealtime(
    input: HubRealtimeInput,
    onMessage: (message: HubRealtimeMessage) => void
  ): HubRealtimeHandle {
    if (
      input.collections.length > 256 ||
      !/^[a-z][a-z0-9_-]*(,[a-z][a-z0-9_-]*)*$/.test(input.collections)
    ) {
      throw new Error('Store Hub realtime collections are invalid');
    }
    if (
      input.lastEventId !== undefined &&
      (input.lastEventId.length > 20 || !/^\d+$/.test(input.lastEventId))
    ) {
      throw new Error('Store Hub realtime cursor is invalid');
    }

    const controller = new AbortController();
    let finished = false;
    let activeReader: ReadableStreamDefaultReader<Uint8Array> | null = null;

    const close = () => {
      if (finished) return;
      finished = true;
      realtimeClosers.delete(close);
      controller.abort();
      void activeReader?.cancel().catch(() => {});
      activeReader = null;
    };
    realtimeClosers.add(close);

    async function connect(allowRefresh: boolean): Promise<Response> {
      let token = currentAccessToken;
      if (!token) token = (await refresh()).token;
      const url = new URL('/api/realtime/subscribe', `${hubUrl}/`);
      url.searchParams.set('collections', input.collections);
      const headers = new Headers({
        accept: 'text/event-stream',
        authorization: `Bearer ${token}`,
      });
      try {
        const pinnedDeviceId = (await options.getDeviceId?.())?.trim() || null;
        if (pinnedDeviceId) headers.set('x-device-id', pinnedDeviceId);
      } catch {
        // Best-effort device header pinning on realtime streams.
      }
      try {
        const pinnedSiteId = (await options.getPairedSiteId?.())?.trim() || null;
        if (pinnedSiteId) headers.set('x-site-id', pinnedSiteId);
      } catch {
        // Best-effort site header pinning on realtime streams.
      }
      if (input.lastEventId) headers.set('last-event-id', input.lastEventId);
      const response = await fetchImpl(url, { method: 'GET', headers, signal: controller.signal });
      if (response.status === 401 && allowRefresh) {
        await response.body?.cancel().catch(() => {});
        await refresh();
        return connect(false);
      }
      if (!response.ok) {
        await response.body?.cancel().catch(() => {});
        throw new HubAuthRemoteError({
          message: `Store Hub realtime failed (${response.status})`,
          status: response.status,
        });
      }
      if (!response.headers.get('content-type')?.includes('text/event-stream')) {
        await response.body?.cancel().catch(() => {});
        throw new Error('Store Hub realtime response has an invalid content type');
      }
      if (!response.body) throw new Error('Store Hub realtime response is not streamable');
      return response;
    }

    const opened = (async () => {
      try {
        const response = await connect(true);
        if (controller.signal.aborted) return;
        const body = response.body;
        if (!body) throw new Error('Store Hub realtime response is not streamable');
        onMessage({ kind: 'open' });
        const reader = body.getReader();
        activeReader = reader;
        const decoder = new TextDecoder();
        const parser = createSseParser(event => onMessage({ kind: 'event', event }));

        void (async () => {
          try {
            while (!controller.signal.aborted) {
              const result = await reader.read();
              if (result.done) break;
              parser.push(decoder.decode(result.value, { stream: true }));
            }
            parser.push(decoder.decode());
            if (!controller.signal.aborted) onMessage({ kind: 'closed' });
          } catch (error) {
            if (!controller.signal.aborted) {
              onMessage({
                kind: 'error',
                message: error instanceof Error ? error.message : 'Store Hub realtime failed',
              });
            }
          } finally {
            activeReader = null;
            close();
          }
        })();
      } catch (error) {
        close();
        throw error;
      }
    })();

    return { opened, close };
  }

  function updateCookies(
    headers: Headers,
    previous?: Pick<StoredHubAuthState, 'refreshToken' | 'csrfToken'>
  ): Pick<StoredHubAuthState, 'refreshToken' | 'csrfToken'> {
    const refreshToken = parseCookie(headers, REFRESH_COOKIE_NAME) ?? previous?.refreshToken;
    const csrfToken = parseCookie(headers, CSRF_COOKIE_NAME) ?? previous?.csrfToken;
    if (!refreshToken || !csrfToken) {
      throw new Error('Store Hub did not provide the required renewable-session cookies');
    }
    return { refreshToken, csrfToken };
  }

  /** Everything after the seal runs synchronously, so a logout cannot slip between check and install. */
  async function installGrant(
    token: string,
    identity: DesktopSessionIdentity,
    cookies: Pick<StoredHubAuthState, 'refreshToken' | 'csrfToken'>,
    expected: number,
    { advanceGeneration }: { advanceGeneration: boolean }
  ): Promise<void> {
    const state: StoredHubAuthState = { version: 1, hubUrl, identity, ...cookies };
    if (options.credentialPersistence === 'memory') {
      requireGeneration(expected);
      memoryState = state;
    } else {
      await assertSafeStorage(options.safeStorage, platform);
      const sealed = await sealString(options.safeStorage, JSON.stringify(state), platform);
      requireGeneration(expected);
      writeSealedState(options.getStatePath(), sealed);
    }
    currentAccessToken = token;
    currentIdentity = identity;
    if (advanceGeneration) generation += 1;
  }

  async function login(input: HubLoginInput): Promise<HubAccessGrant> {
    const expected = generation;
    const response = await call<{ token: string; user: HubAuthUser }>('auth.login', input);
    requireGeneration(expected);
    const cookies = updateCookies(response.headers);
    const identity = toIdentity(response.data.user, response.data.token);
    await installGrant(response.data.token, identity, cookies, expected, {
      advanceGeneration: true,
    });
    closeRealtimeConnections();
    return { token: response.data.token };
  }

  /**
   * Call a cookie-bearing auth procedure. Only an explicit pre-handler CSRF
   * rejection proves that no handler side effect (rotation, handoff, logout)
   * ran, so only that response may repair the companion through one safe
   * same-Hub read and retry once. A 401 replay response or an ambiguous
   * network/server failure is never retried with a rotating credential.
   */
  async function callWithCsrfRepair<T>(
    procedure: string,
    input: unknown,
    auth: { accessToken?: string; state: StoredHubAuthState; deviceId?: string },
    expected: number
  ): Promise<{ response: { data: T; headers: Headers }; state: StoredHubAuthState }> {
    try {
      return { response: await call<T>(procedure, input, auth), state: auth.state };
    } catch (error) {
      if (
        !(error instanceof HubAuthRemoteError) ||
        error.status !== 403 ||
        !error.message.startsWith('CSRF_VALIDATION_FAILED:')
      ) {
        throw error;
      }
    }
    requireGeneration(expected);
    const bootstrap = await fetchImpl(`${hubUrl}/api/trpc/health.check`, {
      method: 'GET',
      redirect: 'error',
      headers: { cookie: `${REFRESH_COOKIE_NAME}=${auth.state.refreshToken}` },
      signal: AbortSignal.timeout(authTimeoutMs),
    });
    // Only the Set-Cookie header matters; release the connection immediately.
    await bootstrap.body?.cancel().catch(() => {});
    requireGeneration(expected);
    if (!bootstrap.ok) {
      throw new HubAuthRemoteError({
        message: 'Store Hub session verification unavailable',
        status: bootstrap.status,
      });
    }
    const csrfToken = parseCookie(bootstrap.headers, CSRF_COOKIE_NAME);
    if (!csrfToken || !/^v1\.[A-Za-z0-9_-]{43}$/.test(csrfToken)) {
      throw new HubAuthRemoteError({
        message: 'Store Hub session must sign in again',
        status: 401,
      });
    }
    const state = { ...auth.state, csrfToken };
    return { response: await call<T>(procedure, input, { ...auth, state }), state };
  }

  async function refresh(): Promise<HubAccessGrant> {
    if (refreshInFlight?.generation === generation) return refreshInFlight.promise;
    const expected = generation;
    const promise = (async () => {
      let state = await loadState();
      if (!state)
        throw new HubAuthRemoteError({ message: 'Store Hub session is missing', status: 401 });
      try {
        const repaired = await callWithCsrfRepair<{ token: string }>(
          'auth.refresh',
          undefined,
          { state },
          expected
        );
        const response = repaired.response;
        state = repaired.state;
        requireGeneration(expected);
        const cookies = updateCookies(response.headers, state);
        await installGrant(
          response.data.token,
          refreshIdentity(state.identity, response.data.token),
          cookies,
          expected,
          { advanceGeneration: false }
        );
        return { token: response.data.token };
      } catch (error) {
        requireGeneration(expected);
        if (error instanceof HubAuthRemoteError && (error.status === 401 || error.status === 403))
          clear();
        throw error;
      }
    })().finally(() => {
      if (refreshInFlight?.promise === promise) refreshInFlight = null;
    });
    refreshInFlight = { generation: expected, promise };
    return promise;
  }

  async function switchStaff(input: HubSwitchStaffInput): Promise<HubAccessGrant> {
    await renewExpiredMemoryAccess();
    const expected = generation;
    const token = currentAccessToken;
    const state = await loadState();
    requireGeneration(expected);
    if (!state || !token) {
      throw new HubAuthRemoteError({ message: 'Store Hub session is missing', status: 401 });
    }
    const deviceId = await options.getDeviceId?.();
    requireGeneration(expected);
    // A companion minted before the Hub bound CSRF to refresh families is
    // repaired once; the pre-handler rejection proves no handoff ran.
    const { response, state: repairedState } = await callWithCsrfRepair<{
      token: string;
      user: HubAuthUser;
      sessionExpiresAt: string;
    }>(
      'auth.switchStaff',
      input,
      {
        accessToken: token,
        state,
        ...(deviceId ? { deviceId } : {}),
      },
      expected
    );
    requireGeneration(expected);
    // Keep the prior operator's stream alive until the remote handoff has
    // committed. A rejected PIN or transient network failure must not strand
    // an otherwise valid session without realtime invalidations.
    closeRealtimeConnections();
    const cookies = updateCookies(response.headers, repairedState);
    const identity = toIdentity(response.data.user, response.data.token);
    await installGrant(response.data.token, identity, cookies, expected, {
      advanceGeneration: true,
    });
    return { token: response.data.token, sessionExpiresAt: response.data.sessionExpiresAt };
  }

  // Native operations bypass the renderer's HTTP 401 retry transport. Renew
  // only an expired access token: a still-valid one must not depend on refresh.
  async function renewExpiredMemoryAccess(): Promise<void> {
    if (
      options.credentialPersistence === 'memory' &&
      memoryState &&
      accessTokenNeedsRenewal(currentAccessToken)
    ) {
      await refresh();
    }
  }

  async function logout(): Promise<void> {
    await renewExpiredMemoryAccess();
    const expected = generation;
    closeRealtimeConnections();
    let state: StoredHubAuthState | null;
    try {
      state = await loadState();
    } catch (error) {
      // An unreadable keychain envelope cannot support later recovery. Remove
      // it fail-closed instead of retaining corrupt credentials forever.
      clear();
      throw error;
    }
    const token = currentAccessToken;
    if (state && token) {
      // Preserve the sealed refresh credential when the remote transaction
      // fails. The renderer can clear its short-lived local grant while the
      // same operator later refreshes and recovers the still-claimed draft.
      await callWithCsrfRepair('auth.logout', undefined, { accessToken: token, state }, expected);
    }
    requireGeneration(expected);
    clear();
  }

  function clear(): void {
    // Invalidate pending auth writes even if deleting the sealed file fails.
    // The caller must report that failure rather than promise forgotten state.
    generation += 1;
    closeRealtimeConnections();
    currentAccessToken = null;
    currentIdentity = null;
    removeStateFile();
  }

  const verifyAccessToken: AccessTokenVerifier = async token =>
    token === currentAccessToken && currentIdentity ? { ...currentIdentity } : null;

  return { login, refresh, switchStaff, logout, request, openRealtime, clear, verifyAccessToken };
}
